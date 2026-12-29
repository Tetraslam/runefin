//! Integration tests for the `runefind` HTTP/SSE API, catalog sync, artwork cache and live
//! Jellyfin updates. Requests go straight to the router, and Jellyfin is a stub on a
//! kernel-assigned loopback port. Nothing here touches the user's config, database or server.

use std::collections::HashMap;
use std::ops::Deref;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::extract::ws::{Message, WebSocketUpgrade};
use axum::extract::{Path, Request as Incoming};
use axum::http::{Request, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::IntoResponse;
use axum::routing::{any, get, post};
use serde_json::{Value, json};
use tokio::sync::{Notify, mpsc};
use tower::ServiceExt;

use runefin_core::JellyfinClient;
use runefin_core::config::Config;
use runefin_core::decider::stream_signature;
use runefin_core::models::{
    Chapter, LibraryView, MediaItem, MediaStream, PersonCredit, TrackDecision,
};
use runefind::sync::{self, ArtworkMissing};
use runefind::{AppState, api, db};

/// Stands in for the Jellyfin API key. It must never leave the daemon.
const TOKEN: &str = "sentinel0123456789abcdef";
const ME: &str = "11112222333344445555666677778888";
const ME_DASHED: &str = "11112222-3333-4444-5555-666677778888";

/// Isolated daemon state, removed from disk when the test ends.
struct TestState(Arc<AppState>);

impl Deref for TestState {
    type Target = Arc<AppState>;
    fn deref(&self) -> &Arc<AppState> {
        &self.0
    }
}

impl Drop for TestState {
    fn drop(&mut self) {
        if let Some(dir) = self.0.offline_dir.parent() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

fn make_test_state() -> TestState {
    let dir = std::env::temp_dir().join(format!("runefind-test-{}", uuid::Uuid::new_v4()));
    let mut cfg = Config {
        jellyfin_user: "Me".into(),
        ..Config::default()
    };
    // Track decisions must not call the real provider.
    cfg.decider.enabled = false;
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
                id: "mov1".into(),
                name: "Arrival".into(),
                item_type: "Movie".into(),
                library_id: Some("lib-movies".into()),
                library_name: Some("Movies".into()),
                production_year: Some(2016),
                runtime_secs: 6960.0,
                media_source_id: Some("src-1".into()),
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
                    MediaStream {
                        index: 3,
                        stream_type: "Subtitle".into(),
                        codec: "subrip".into(),
                        language: Some("eng".into()),
                        is_external: true,
                        display_title: "English sidecar".into(),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
            MediaItem {
                id: "epeva1".into(),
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

    TestState(AppState::isolated(cfg, database, dir))
}

struct Seen {
    path: String,
    line: String,
    auth: String,
    body: String,
}

/// Fake Jellyfin that records every request. Unrouted paths answer 404.
struct Upstream {
    url: String,
    seen: Arc<Mutex<Vec<Seen>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Upstream {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Upstream {
    async fn start(routes: Router) -> Self {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        let app = routes
            .fallback(|| async { StatusCode::NOT_FOUND })
            .layer(middleware::from_fn(move |req: Incoming, next: Next| {
                let log = log.clone();
                async move {
                    let (parts, body) = req.into_parts();
                    let bytes = to_bytes(body, 1024 * 1024).await.unwrap();
                    log.lock().unwrap().push(Seen {
                        path: parts.uri.path().to_string(),
                        line: format!("{} {}", parts.method, parts.uri),
                        auth: parts
                            .headers
                            .get(header::AUTHORIZATION)
                            .and_then(|h| h.to_str().ok())
                            .unwrap_or_default()
                            .to_string(),
                        body: String::from_utf8_lossy(&bytes).into_owned(),
                    });
                    next.run(Request::from_parts(parts, Body::from(bytes)))
                        .await
                }
            }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { url, seen, task }
    }

    /// Points the daemon at this server with the user already resolved.
    async fn attach(&self, state: &AppState) {
        *state.jellyfin.write().await = Some(JellyfinClient::new(&self.url, TOKEN).unwrap());
        *state.user_id.write().await = Some(ME.into());
    }

    fn lines(&self) -> Vec<String> {
        let seen = self.seen.lock().unwrap();
        seen.iter().map(|r| r.line.clone()).collect()
    }

    fn paths(&self) -> Vec<String> {
        let seen = self.seen.lock().unwrap();
        seen.iter().map(|r| r.path.clone()).collect()
    }

    fn bodies(&self, path: &str) -> Vec<Value> {
        let seen = self.seen.lock().unwrap();
        seen.iter()
            .filter(|r| r.path == path)
            .map(|r| serde_json::from_str(&r.body).unwrap())
            .collect()
    }

    /// Every request must carry the token in its header and nowhere else.
    fn assert_header_auth_only(&self) {
        for r in self.seen.lock().unwrap().iter() {
            assert!(r.auth.contains(TOKEN), "unauthenticated: {}", r.line);
            assert!(!r.line.contains(TOKEN), "token in URL");
        }
    }
}

fn get_req(uri: &str) -> Request<Body> {
    Request::get(uri).body(Body::empty()).unwrap()
}

fn post_req(uri: &str, body: Value) -> Request<Body> {
    Request::post(uri)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

/// Polls until `check` returns a value. Fails the test after ten seconds.
async fn eventually<T>(what: &str, mut check: impl FnMut() -> Option<T>) -> T {
    for _ in 0..500 {
        if let Some(v) = check() {
            return v;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for {what}");
}

fn stored(state: &AppState, id: &str) -> MediaItem {
    state.db.lock().unwrap().get_item(id).unwrap().unwrap()
}

const MOVIE: &str = "abcdef0123456789abcdef0123456789";
const EPISODE: &str = "11111111111111111111111111111111";

fn add_media_ids(state: &AppState) {
    let mut movie = stored(state, "mov1");
    movie.id = MOVIE.into();
    let mut episode = stored(state, "epeva1");
    episode.id = EPISODE.into();
    state
        .db
        .lock()
        .unwrap()
        .upsert_items_batch(&[movie, episode])
        .unwrap();
}

async fn json_resp(app: &Router, req: Request<Body>) -> (StatusCode, Value) {
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, val)
}

#[tokio::test]
async fn home_search_tracks_queue_and_admin_validation() {
    let state = make_test_state();
    let app = api::router(state.clone());

    // 1. Health & Home
    let (st, health) = json_resp(&app, Request::get("/health").body(Body::empty()).unwrap()).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(health["ok"], true);

    let (st, home) = json_resp(&app, Request::get("/home").body(Body::empty()).unwrap()).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(home["hero"]["id"], "epeva1");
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
    assert_eq!(s["local"][0]["id"], "mov1");

    // 3. Track brain on Evangelion picks jpn + full ASS over default eng dub + signs
    let (st, dec) = json_resp(
        &app,
        Request::get("/tracks/epeva1/decide")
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
            .body(Body::from(json!({ "item_id": "mov1" }).to_string()))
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

#[tokio::test]
async fn search_survives_odd_input_and_follows_updates() {
    let state = make_test_state();
    let app = api::router(state.clone());
    let search = async |q: &str| -> Vec<String> {
        let uri = format!("/search?q={}", urlencoding::encode(q));
        let (st, body) = json_resp(&app, get_req(&uri)).await;
        assert_eq!(st, StatusCode::OK, "{q}");
        let hits = body["local"].as_array().unwrap();
        hits.iter()
            .map(|h| h["id"].as_str().unwrap().to_string())
            .collect()
    };

    assert_eq!(search("arriv").await, ["mov1"]);
    assert_eq!(search("denis vill").await, ["mov1"]);
    assert_eq!(search("evangelion").await, ["epeva1"]);
    // Every word has to match.
    assert!(search("arrival evangelion").await.is_empty());
    // FTS5 syntax is plain text here.
    for q in ["\"", "*", "(", "name:", "a\" OR \"b", "NEAR(", "-"] {
        search(q).await;
    }

    let mut renamed = stored(&state, "mov1");
    renamed.name = "Amélie".into();
    state
        .db
        .lock()
        .unwrap()
        .upsert_items_batch(&[renamed])
        .unwrap();
    assert_eq!(search("amelie").await, ["mov1"]);
    assert!(search("arrival").await.is_empty());
}

#[tokio::test]
async fn upstream_failures_never_reveal_credentials() {
    let leak = format!("boom api_key={TOKEN}");
    let upstream = Upstream::start(Router::new().fallback(any(move || {
        let leak = leak.clone();
        async move { (StatusCode::INTERNAL_SERVER_ERROR, leak) }
    })))
    .await;
    let state = make_test_state();
    add_media_ids(&state);
    upstream.attach(&state).await;
    let mut events = state.events.subscribe();
    let app = api::router(state.clone());

    for uri in [
        "/admin/users",
        "/admin/api-keys",
        "/admin/logs/x.log",
        "/sessions",
        "/syncplay",
        &format!("/proxy/stream/{MOVIE}"),
        "/proxy/subtitle/mov1/3",
        &format!("/items/{MOVIE}/artwork/Primary"),
    ] {
        let resp = app.clone().oneshot(get_req(uri)).await.unwrap();
        assert!(!resp.status().is_success(), "{uri}");
        let headers = format!("{:?}", resp.headers());
        let body = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
        let text = headers + &String::from_utf8_lossy(&body);
        assert!(!text.contains(TOKEN), "{uri} leaked the token");
        assert!(!text.contains("boom"), "{uri} relayed the upstream body");
    }

    let (st, _) = json_resp(&app, post_req("/downloads/mov1", json!({}))).await;
    assert_eq!(st, StatusCode::OK);
    let failed = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let ev = events.recv().await.unwrap();
            assert!(!ev.payload.to_string().contains(TOKEN));
            if ev.payload["status"] == "failed" {
                return ev.payload;
            }
        }
    })
    .await
    .unwrap();
    assert!(!failed["error"].as_str().unwrap().is_empty());
    let (_, downloads) = json_resp(&app, get_req("/downloads")).await;
    assert_eq!(downloads[0]["status"], "failed");
    assert!(!downloads.to_string().contains(TOKEN));
    upstream.assert_header_auth_only();
}

#[tokio::test]
async fn duplicate_download_is_refused_while_the_first_runs() {
    let release = Arc::new(Notify::new());
    let gate = release.clone();
    let upstream = Upstream::start(Router::new().route(
        "/Videos/mov1/{file}",
        get(move || {
            let gate = gate.clone();
            async move {
                gate.notified().await;
                "movie bytes"
            }
        }),
    ))
    .await;
    let state = make_test_state();
    upstream.attach(&state).await;
    let app = api::router(state.clone());
    let transfers = || {
        let paths = upstream.paths();
        paths.iter().filter(|p| p.contains("/stream.")).count()
    };

    let (st, _) = json_resp(&app, post_req("/downloads/mov1", json!({}))).await;
    assert_eq!(st, StatusCode::OK);
    eventually("the transfer", || (transfers() == 1).then_some(())).await;
    let (st, err) = json_resp(&app, post_req("/downloads/mov1", json!({}))).await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert!(err["error"].as_str().unwrap().contains("already"));

    release.notify_one();
    let job = eventually("the download", || {
        let job = state.db.lock().unwrap().get_download("mov1").unwrap()?;
        (job.status == "completed").then_some(job)
    })
    .await;
    let file = std::fs::read(job.local_path.unwrap()).unwrap();
    assert_eq!(file, b"movie bytes");
    assert_eq!(transfers(), 1);
}

#[tokio::test]
async fn stored_keys_are_masked_in_every_response() {
    let secret = "deadbeefcafef00d1234567890abcdef";
    let keys = json!({ "Items": [{ "AccessToken": secret, "AppName": "Seerr" }] });
    let upstream = Upstream::start(Router::new().route(
        "/Auth/Keys",
        get(move || {
            let keys = keys.clone();
            async move { axum::Json(keys) }
        }),
    ))
    .await;
    let state = make_test_state();
    upstream.attach(&state).await;
    {
        let mut cfg = state.config.write().await;
        cfg.jellyfin_api_key = Some(TOKEN.into());
        cfg.decider.key = Some(TOKEN.into());
        cfg.ecosystem.seerr_api_key = Some(TOKEN.into());
        cfg.ecosystem.bazarr_api_key = Some(TOKEN.into());
    }
    let app = api::router(state.clone());

    let (st, list) = json_resp(&app, get_req("/admin/api-keys")).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(list[0]["app_name"], "Seerr");
    let (st, overview) = json_resp(&app, get_req("/admin/overview")).await;
    assert_eq!(st, StatusCode::OK);
    for key in [&list[0], &overview["api_keys"][0]] {
        assert!(key["access_token"].as_str().unwrap().starts_with('•'));
    }
    assert!(!list.to_string().contains(secret));
    assert!(!overview.to_string().contains(secret));

    let (st, cfg) = json_resp(&app, get_req("/config")).await;
    assert_eq!(st, StatusCode::OK);
    assert!(!cfg.to_string().contains(TOKEN));
    for path in [
        "/jellyfin_api_key",
        "/decider/key",
        "/ecosystem/seerr_api_key",
        "/ecosystem/bazarr_api_key",
    ] {
        assert!(cfg.pointer(path).unwrap().is_string(), "{path} looks unset");
    }
}

#[tokio::test]
async fn commands_report_whether_a_desktop_app_is_listening() {
    let state = make_test_state();
    let app = api::router(state.clone());
    let connected = async || {
        let req = post_req("/playback/command", json!({ "cmd": "pause" }));
        let (st, body) = json_resp(&app, req).await;
        assert_eq!(st, StatusCode::OK);
        body["ui_connected"].as_bool().unwrap()
    };
    let events = async |uri: &str| app.clone().oneshot(get_req(uri)).await.unwrap().into_body();

    assert!(!connected().await);
    // A CLI watcher is not a player.
    let _watcher = events("/events").await;
    assert!(!connected().await);

    let ui = events("/events?client=ui").await;
    assert!(connected().await);
    let mut stream = ui.into_data_stream();
    let frame = tokio::time::timeout(
        Duration::from_secs(5),
        futures_util::StreamExt::next(&mut stream),
    )
    .await
    .unwrap()
    .unwrap()
    .unwrap();
    assert!(String::from_utf8_lossy(&frame).contains("playback.command"));

    drop(stream);
    assert!(!connected().await);
}

#[tokio::test]
async fn health_counts_attached_desktop_apps() {
    let state = make_test_state();
    let app = api::router(state.clone());
    let health = async || {
        let (st, body) = json_resp(&app, get_req("/health")).await;
        assert_eq!(st, StatusCode::OK);
        (
            body["ui_connected"].as_bool().unwrap(),
            body["ui_subscribers"].as_u64().unwrap(),
        )
    };
    let events = async |uri: &str| app.clone().oneshot(get_req(uri)).await.unwrap().into_body();

    assert_eq!(health().await, (false, 0));
    let _watcher = events("/events").await;
    assert_eq!(health().await, (false, 0));
    let first = events("/events?client=ui").await;
    let second = events("/events?client=ui").await;
    assert_eq!(health().await, (true, 2));
    drop(first);
    assert_eq!(health().await, (true, 1));
    drop(second);
    assert_eq!(health().await, (false, 0));
}

#[tokio::test]
async fn malformed_media_ids_are_refused_before_jellyfin() {
    let upstream = Upstream::start(Router::new()).await;
    let state = make_test_state();
    add_media_ids(&state);
    upstream.attach(&state).await;
    let app = api::router(state.clone());
    for id in [
        "stage3missing",
        "abcdef",
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaag",
        "abcdef0-12345-6789-abcd-ef0123456789",
        "",
        "mov-1",
        "a_b",
        "a.b",
        "%20",
        "a%2Fb",
        "..%2Fx",
        "%C3%A9",
        "%FF",
    ] {
        for uri in [
            format!("/proxy/stream/{id}"),
            format!("/items/{id}/artwork/Primary"),
        ] {
            for method in ["GET", "HEAD"] {
                let req = Request::builder().method(method).uri(&uri);
                let resp = app.clone().oneshot(req.body(Body::empty()).unwrap()).await;
                let resp = resp.unwrap();
                assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{method} {uri}");
                if method == "GET" && id == "stage3missing" {
                    let bytes = to_bytes(resp.into_body(), 1024).await.unwrap();
                    assert_eq!(
                        serde_json::from_slice::<Value>(&bytes).unwrap(),
                        json!({"error":"invalid item id"})
                    );
                }
            }
        }
    }
    for uri in [
        "/proxy/stream/00000000000000000000000000000000",
        "/items/00000000000000000000000000000000/artwork/Primary",
    ] {
        assert_eq!(json_resp(&app, get_req(uri)).await.0, StatusCode::NOT_FOUND);
    }
    assert!(upstream.lines().is_empty());

    // Well-formed ids still go through.
    for uri in [
        "/proxy/stream/ABCDEF01-2345-6789-ABCD-EF0123456789",
        &format!("/items/{MOVIE}/artwork/Primary"),
    ] {
        let status = app.clone().oneshot(get_req(uri)).await.unwrap().status();
        assert_ne!(status, StatusCode::BAD_REQUEST, "{uri}");
    }
    assert!(upstream.paths().iter().any(|p| p.starts_with("/Videos/")));
    assert!(upstream.paths().iter().any(|p| p.starts_with("/Items/")));
}

#[tokio::test]
async fn cold_catalog_maps_upstream_item_errors_to_not_found() {
    for status in [
        StatusCode::BAD_REQUEST,
        StatusCode::NOT_FOUND,
        StatusCode::INTERNAL_SERVER_ERROR,
    ] {
        let upstream =
            Upstream::start(Router::new().route("/{*path}", get(move || async move { status })))
                .await;
        let state = make_test_state();
        *state.db.lock().unwrap() = db::Db::open_in_memory().unwrap();
        upstream.attach(&state).await;
        let app = api::router(state.clone());
        for uri in [
            format!("/proxy/stream/{MOVIE}"),
            format!("/items/{MOVIE}/artwork/Primary"),
        ] {
            assert_eq!(
                json_resp(&app, get_req(&uri)).await.0,
                StatusCode::NOT_FOUND
            );
        }
        assert!(upstream.lines().len() >= 2);
    }
}

/// Lovely Runner E1 as synced: French dub and Korean original both flagged default, resumed with
/// the server defaults. An older policy cached the dub.
#[tokio::test]
async fn cached_dub_from_an_older_policy_is_not_served() {
    let track = |index, kind: &str, lang: &str, is_default| MediaStream {
        index,
        stream_type: kind.into(),
        codec: if kind == "Audio" { "eac3" } else { "subrip" }.into(),
        language: Some(lang.into()),
        is_default,
        ..Default::default()
    };
    let episode = MediaItem {
        id: "runner1".into(),
        name: "Episode 1".into(),
        item_type: "Episode".into(),
        series_id: Some("runner".into()),
        season_number: Some(1),
        episode_number: Some(1),
        position_secs: 600.0,
        original_language: Some("kor".into()),
        default_audio_index: Some(1),
        default_subtitle_index: Some(4),
        streams: vec![
            track(1, "Audio", "fre", true),
            track(2, "Audio", "kor", true),
            track(4, "Subtitle", "fre", true),
        ],
        ..Default::default()
    };
    let layout = stream_signature(&episode.streams);
    let row = |source: &str, stream_signature: String| TrackDecision {
        item_id: "runner1".into(),
        series_id: Some("runner".into()),
        audio_index: Some(1),
        subtitle_index: Some(4),
        secondary_subtitle_index: None,
        reason: "stale".into(),
        source: source.into(),
        confidence: 0.85,
        stream_signature,
    };
    let state = make_test_state();
    let app = api::router(state.clone());
    let fetch = async |uri: &str| json_resp(&app, get_req(uri)).await.1;
    let save = |d: &TrackDecision, wide| {
        state
            .db
            .lock()
            .unwrap()
            .save_track_decision(d, wide)
            .unwrap();
    };
    state
        .db
        .lock()
        .unwrap()
        .upsert_items_batch(std::slice::from_ref(&episode))
        .unwrap();

    for source in ["heuristic", "decider"] {
        // The key the previous release computed for this item.
        save(
            &row(source, format!("{layout}|orig=ko0|a=Some(1)|s=Some(4)")),
            false,
        );
        let detail = fetch("/items/runner1").await;
        assert_eq!(detail["track_decision"], Value::Null, "{source}");
        let decision = fetch("/tracks/runner1/decide").await;
        assert_eq!(decision["audio_index"], 2, "{source}: {decision}");
        assert_ne!(decision["subtitle_index"], 4, "{source}");
        // The fresh answer replaced the stale row.
        let detail = fetch("/items/runner1").await;
        assert_eq!(detail["track_decision"], decision);
    }

    // Someone who picked the dub keeps it, including through an upgrade.
    save(&row("user_override", layout), true);
    let decision = fetch("/tracks/runner1/decide").await;
    assert_eq!(decision["source"], "user_override");
    assert_eq!(decision["audio_index"], 1);
    assert_eq!(decision["subtitle_index"], 4);
}

#[tokio::test]
async fn subtitle_proxy_serves_only_catalogued_external_tracks() {
    const SRT: &str = "1\n00:00:01,000 --> 00:00:02,000\nHello\n";
    let upstream = Upstream::start(Router::new().route(
        "/Videos/mov1/src-1/Subtitles/3/0/Stream.srt",
        get(|| async { SRT }),
    ))
    .await;
    let state = make_test_state();
    upstream.attach(&state).await;
    let app = api::router(state.clone());

    for (uri, why) in [
        ("/proxy/subtitle/mov1/1", "audio"),
        ("/proxy/subtitle/mov1/2", "embedded"),
        ("/proxy/subtitle/mov1/9", "unknown index"),
        ("/proxy/subtitle/mov1/-1", "off"),
        ("/proxy/subtitle/nope/3", "unknown item"),
        ("/proxy/subtitle/..%2FUsers/3", "path"),
    ] {
        let (st, _) = json_resp(&app, get_req(uri)).await;
        assert!(st.is_client_error(), "{why}: {st}");
    }
    assert!(upstream.lines().is_empty(), "invalid track was requested");

    let resp = app
        .clone()
        .oneshot(get_req("/proxy/subtitle/mov1/3"))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(to_bytes(resp.into_body(), 4096).await.unwrap(), SRT);
    upstream.assert_header_auth_only();
}

#[tokio::test]
async fn room_filter_refuses_guests_it_cannot_account_for() {
    let upstream = Upstream::start(
        Router::new()
            .route(
                "/Users",
                get(|| async {
                    axum::Json(json!([
                        { "Id": ME, "Name": "Me" },
                        { "Id": "sam", "Name": "Sam" },
                        { "Id": "broken", "Name": "Broken" },
                    ]))
                }),
            )
            .route(
                "/Users/sam/Items",
                get(|| async { axum::Json(json!({ "Items": [{ "Id": "mov1" }] })) }),
            )
            .route(
                "/Users/broken/Items",
                get(|| async { StatusCode::INTERNAL_SERVER_ERROR }),
            ),
    )
    .await;
    let state = make_test_state();
    let app = api::router(state.clone());
    let filter = async |users: Value| {
        json_resp(
            &app,
            post_req("/room-filter", json!({ "other_users": users })),
        )
        .await
    };

    // No guests works without a server. Guests do not.
    let (st, all) = filter(json!([])).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(all[0]["id"], "mov1");
    assert!(!filter(json!(["Sam"])).await.0.is_success());

    upstream.attach(&state).await;
    let (st, err) = filter(json!(["Sam", "Nobody"])).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert!(err["error"].as_str().unwrap().contains("Nobody"));

    let (st, picks) = filter(json!(["sam"])).await;
    assert_eq!(st, StatusCode::OK);
    assert!(picks.as_array().unwrap().is_empty(), "Sam has seen it");

    assert_eq!(filter(json!(["Broken"])).await.0, StatusCode::BAD_GATEWAY);
}

#[tokio::test]
async fn password_and_volume_are_validated_before_jellyfin_is_called() {
    let upstream = Upstream::start(
        Router::new()
            .route(
                "/Sessions",
                get(|| async {
                    axum::Json(json!([{
                        "Id": "tv", "DeviceName": "TV", "SupportsRemoteControl": true,
                        "SupportedCommands": ["SetVolume"],
                    }]))
                }),
            )
            .route(
                "/Sessions/tv/Command",
                post(|| async { StatusCode::NO_CONTENT }),
            )
            .route("/Users/Password", post(|| async { StatusCode::NO_CONTENT })),
    )
    .await;
    let state = make_test_state();
    upstream.attach(&state).await;
    let app = api::router(state.clone());

    for password in ["", "   "] {
        let body = json!({ "password": password });
        let (st, _) = json_resp(&app, post_req("/admin/users/sam/password", body)).await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
    }
    for volume in [json!(-1), json!(101), json!(300)] {
        let body = json!({ "volume": volume });
        let (st, _) = json_resp(&app, post_req("/cast/tv/volume", body)).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{volume}");
    }
    for uri in ["/admin/users/sam/password", "/cast/tv/volume"] {
        let (st, _) = json_resp(&app, post_req(uri, json!({}))).await;
        assert!(st.is_client_error(), "{uri} accepted an empty body");
    }
    assert!(upstream.lines().is_empty(), "invalid input went upstream");

    // Spaces are part of a password.
    let body = json!({ "password": " hunter2 " });
    let (st, _) = json_resp(&app, post_req("/admin/users/sam/password", body)).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        upstream.bodies("/Users/Password"),
        [json!({ "NewPw": " hunter2 " })]
    );
    let (st, _) = json_resp(&app, post_req("/cast/tv/volume", json!({ "volume": 35 }))).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        upstream.bodies("/Sessions/tv/Command"),
        [json!({ "Name": "SetVolume", "Arguments": { "Volume": "35" } })]
    );
}

// ---- Artwork ----

#[tokio::test]
async fn identical_artwork_requests_share_one_download() {
    let release = Arc::new(Notify::new());
    let gate = release.clone();
    let upstream = Upstream::start(Router::new().route(
        "/Items/mov1/Images/Primary",
        get(move || {
            let gate = gate.clone();
            async move {
                gate.notified().await;
                "jpeg"
            }
        }),
    ))
    .await;
    let state = make_test_state();
    upstream.attach(&state).await;
    let fetch = || {
        let state = state.clone();
        tokio::spawn(async move { sync::ensure_artwork(&state, "mov1", "Primary", 400).await })
    };

    let leader = fetch();
    eventually("the download", || {
        (upstream.lines().len() == 1).then_some(())
    })
    .await;
    let waiters: Vec<_> = (0..31).map(|_| fetch()).collect();
    tokio::task::yield_now().await;
    // The first viewer leaving must not cancel it for the rest.
    leader.abort();
    assert!(leader.await.unwrap_err().is_cancelled());
    release.notify_one();
    for waiter in waiters {
        let path = waiter.await.unwrap().unwrap();
        assert_eq!(std::fs::read(path).unwrap(), b"jpeg");
    }
    assert_eq!(upstream.lines().len(), 1);
}

#[tokio::test]
async fn artwork_falls_back_only_when_an_image_is_missing() {
    let upstream = Upstream::start(
        Router::new()
            .route("/Items/ser-eva/Images/Primary", get(|| async { "poster" }))
            .route(
                "/Items/{id}/Images/Backdrop",
                get(
                    |axum::extract::Path(id): axum::extract::Path<String>| async move {
                        if id == MOVIE || id == "mov1" {
                            StatusCode::INTERNAL_SERVER_ERROR
                        } else {
                            StatusCode::NOT_FOUND
                        }
                    },
                ),
            ),
    )
    .await;
    let state = make_test_state();
    upstream.attach(&state).await;
    let mut ep = stored(&state, "epeva1");
    ep.backdrop_image_tag = Some("parent-tag".into());
    state
        .db
        .lock()
        .unwrap()
        .upsert_items_batch(std::slice::from_ref(&ep))
        .unwrap();

    let path = sync::ensure_artwork(&state, "epeva1", "Backdrop", 400)
        .await
        .unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"poster");
    let order = [
        "/Items/epeva1/Images/Backdrop",
        "/Items/epeva1/Images/Thumb",
        "/Items/epeva1/Images/Primary",
        "/Items/ser-eva/Images/Primary",
    ];
    assert_eq!(upstream.paths(), order);
    assert!(!upstream.lines()[0].contains("parent-tag"));

    // The substitute is cached until the item's tags change.
    sync::ensure_artwork(&state, "epeva1", "Backdrop", 400)
        .await
        .unwrap();
    assert_eq!(upstream.paths().len(), 4);
    ep.thumb_image_tag = Some("new".into());
    state.db.lock().unwrap().upsert_items_batch(&[ep]).unwrap();
    sync::ensure_artwork(&state, "epeva1", "Backdrop", 400)
        .await
        .unwrap();
    assert_eq!(upstream.paths().len(), 8);

    // An outage is not a missing image.
    let err = sync::ensure_artwork(&state, "mov1", "Backdrop", 400)
        .await
        .unwrap_err();
    assert!(!err.is::<ArtworkMissing>());
    assert_eq!(upstream.paths().len(), 9);

    // Known gaps are not requested again for a while. A logo has no substitute.
    for _ in 0..2 {
        let err = sync::ensure_artwork(&state, "epeva1", "Logo", 400)
            .await
            .unwrap_err();
        assert!(err.is::<ArtworkMissing>());
        assert_eq!(upstream.paths().len(), 10);
    }
    add_media_ids(&state);
    let app = api::router(state.clone());
    for (path, status) in [
        (
            format!("/items/{EPISODE}/artwork/Logo"),
            StatusCode::NOT_FOUND,
        ),
        (
            format!("/items/{MOVIE}/artwork/Backdrop"),
            StatusCode::BAD_GATEWAY,
        ),
    ] {
        assert_eq!(
            app.clone().oneshot(get_req(&path)).await.unwrap().status(),
            status
        );
    }
}

// ---- Sync and live updates ----

#[tokio::test]
async fn overlapping_syncs_share_a_pass_and_keep_newer_local_progress() {
    let release = Arc::new(Notify::new());
    let gate = release.clone();
    let upstream = Upstream::start(
        Router::new()
            .route(
                "/Users/{id}/Views",
                get(|| async {
                    axum::Json(json!({ "Items": [
                        { "Id": "lib-movies", "Name": "Movies", "CollectionType": "movies" }
                    ]}))
                }),
            )
            .route(
                "/Users/{id}/Items",
                get(move || {
                    let gate = gate.clone();
                    async move {
                        gate.notified().await;
                        axum::Json(json!({ "TotalRecordCount": 1, "Items": [{
                            "Id": "mov1", "Name": "Arrival (new cut)", "Type": "Movie",
                            "UserData": { "PlaybackPositionTicks": 0, "Played": false },
                        }]}))
                    }
                }),
            ),
    )
    .await;
    let state = make_test_state();
    upstream.attach(&state).await;
    let fetches = || {
        let paths = upstream.paths();
        paths.iter().filter(|p| p.ends_with("/Items")).count()
    };

    let first = tokio::spawn(sync::sync_all(state.clone()));
    eventually("the library fetch", || (fetches() == 1).then_some(())).await;
    let second = tokio::spawn(sync::sync_all(state.clone()));
    // Watched while the stale listing is still on its way.
    state
        .db
        .lock()
        .unwrap()
        .update_local_progress("mov1", 900.0, None)
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    release.notify_one();

    assert_eq!(first.await.unwrap().unwrap(), 1);
    assert_eq!(second.await.unwrap().unwrap(), 1);
    assert_eq!(fetches(), 1);
    let item = stored(&state, "mov1");
    assert_eq!(item.name, "Arrival (new cut)");
    assert_eq!(item.position_secs, 900.0);
}

/// A socket the test can write to. Dropping the sender disconnects the daemon.
type Socket = mpsc::UnboundedSender<Value>;

fn socket_routes(
    sockets: mpsc::UnboundedSender<Socket>,
    received: Arc<Mutex<Vec<Value>>>,
) -> Router {
    Router::new().route(
        "/socket",
        get(move |ws: WebSocketUpgrade| async move {
            ws.on_upgrade(move |mut ws| async move {
                let (tx, mut rx) = mpsc::unbounded_channel::<Value>();
                let _ = sockets.send(tx);
                loop {
                    tokio::select! {
                        out = rx.recv() => {
                            let Some(msg) = out else { return };
                            if ws.send(Message::text(msg.to_string())).await.is_err() {
                                return;
                            }
                        }
                        frame = ws.recv() => match frame {
                            Some(Ok(Message::Text(t))) => {
                                received.lock().unwrap().push(serde_json::from_str(&t).unwrap());
                            }
                            Some(Ok(_)) => {}
                            _ => return,
                        }
                    }
                }
            })
        }),
    )
}

fn session(id: &str, user: &str, device: &str, item: &str, secs: i64) -> Value {
    json!({
        "Id": id, "UserId": user, "DeviceId": device,
        "NowPlayingItem": { "Id": item },
        "PlayState": { "PositionTicks": secs * 10_000_000, "IsPaused": false },
    })
}

fn sessions(list: Value) -> Value {
    json!({ "MessageType": "Sessions", "Data": list })
}

#[tokio::test]
async fn live_socket_follows_playback_and_reconnects() {
    let (sockets_tx, mut sockets) = mpsc::unbounded_channel();
    let received = Arc::new(Mutex::new(Vec::new()));
    let upstream = Upstream::start(
        socket_routes(sockets_tx, received.clone())
            .route(
                "/Users/{user}/Items/{id}",
                get(|Path((_, id)): Path<(String, String)>| async move {
                    axum::Json(json!({
                        "Id": id, "Name": "Angel Attack", "Type": "Episode",
                        "UserData": { "PlaybackPositionTicks": 0, "Played": true },
                    }))
                }),
            )
            .route(
                "/Users/{user}/Views",
                get(|| async { axum::Json(json!({ "Items": [] })) }),
            ),
    )
    .await;
    let state = make_test_state();
    upstream.attach(&state).await;
    let own_device = JellyfinClient::new("http://x", TOKEN)
        .unwrap()
        .device_id()
        .to_string();
    let mut events = state.events.subscribe();
    let listener = tokio::spawn(sync::listen_websocket(state.clone()));
    let wait = Duration::from_secs(10);

    let socket = tokio::time::timeout(wait, sockets.recv())
        .await
        .unwrap()
        .unwrap();
    eventually("the subscription", || {
        let received = received.lock().unwrap();
        (received.first()? == &json!({ "MessageType": "SessionsStart", "Data": "0,1000" }))
            .then_some(())
    })
    .await;
    socket
        .send(json!({ "MessageType": "ForceKeepAlive", "Data": 60 }))
        .unwrap();
    eventually("a keepalive", || {
        let received = received.lock().unwrap();
        received
            .iter()
            .any(|m| m["MessageType"] == "KeepAlive")
            .then_some(())
    })
    .await;

    // Only this user's other devices count. The dashed id is the same user.
    socket
        .send(sessions(json!([
            session("a", "someone-else", "tv", "mov1", 50),
            session("b", ME, &own_device, "mov1", 60),
            session("c", ME_DASHED, "tv", "epeva1", 700),
        ])))
        .unwrap();
    eventually("the remote position", || {
        (stored(&state, "epeva1").position_secs == 700.0).then_some(())
    })
    .await;
    assert_eq!(stored(&state, "mov1").position_secs, 0.0);

    // Losing the connection says nothing about playback.
    drop(socket);
    let socket = tokio::time::timeout(wait, sockets.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored(&state, "epeva1").position_secs, 700.0);
    eventually("a repair sync", || {
        let paths = upstream.paths();
        paths.iter().any(|p| p.ends_with("/Views")).then_some(())
    })
    .await;

    // The next snapshot shows that it stopped, and Jellyfin knows how it ended.
    socket.send(sessions(json!([]))).unwrap();
    let ep = eventually("the final state", || {
        let ep = stored(&state, "epeva1");
        ep.played.then_some(ep)
    })
    .await;
    assert_eq!(ep.position_secs, 0.0);
    // A sparse reply must not cost the item its library or tracks.
    assert_eq!(ep.library_id.as_deref(), Some("lib-shows"));
    assert_eq!(ep.streams.len(), 4);

    let entry = |id: &str| json!({ "ItemId": id, "PlaybackPositionTicks": 0, "Played": true });
    socket
        .send(json!({ "MessageType": "UserDataChanged", "Data": {
            "UserId": "someone-else", "UserDataList": [entry("mov1")],
        }}))
        .unwrap();
    socket
        .send(json!({ "MessageType": "UserDataChanged", "Data": {
            "UserId": ME, "UserDataList": [{ "ItemId": "mov1", "IsFavorite": true }],
        }}))
        .unwrap();
    let movie = eventually("the favorite", || {
        let movie = stored(&state, "mov1");
        movie.is_favorite.then_some(movie)
    })
    .await;
    assert!(!movie.played);

    listener.abort();
    upstream.assert_header_auth_only();
    let mut kinds = Vec::new();
    while let Ok(ev) = events.try_recv() {
        kinds.push(ev.kind);
    }
    for kind in ["item.updated", "sessions.updated", "sync.updated"] {
        assert!(kinds.iter().any(|k| k == kind), "no {kind} event");
    }
}

#[tokio::test]
async fn rejected_socket_is_not_hammered() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let count = attempts.clone();
    let upstream = Upstream::start(Router::new().route(
        "/socket",
        get(move || {
            count.fetch_add(1, Ordering::SeqCst);
            async { (StatusCode::UNAUTHORIZED, Bytes::new()).into_response() }
        }),
    ))
    .await;
    let state = make_test_state();
    upstream.attach(&state).await;
    let listener = tokio::spawn(sync::listen_websocket(state.clone()));
    eventually("the first attempt", || {
        (attempts.load(Ordering::SeqCst) == 1).then_some(())
    })
    .await;
    // An ordinary failure would have been retried within a second.
    tokio::time::sleep(Duration::from_millis(1300)).await;
    assert_eq!(attempts.load(Ordering::SeqCst), 1);

    // A new key is tried at once.
    *state.jellyfin.write().await = Some(JellyfinClient::new(&upstream.url, "other").unwrap());
    state.emit("config.updated", json!({}));
    eventually("the retry", || {
        (attempts.load(Ordering::SeqCst) == 2).then_some(())
    })
    .await;
    listener.abort();
}

// ---- Seerr route fixtures -------------------------------------------------

const SEERR_KEY: &str = "seerr-sentinel-key-0123456789";
const SEERR_UPSTREAM_SECRET: &str = "radarr-upstream-secret-key";

#[derive(Clone)]
struct SeerrReply {
    status: u16,
    content_type: Option<&'static str>,
    body: Vec<u8>,
    gate: Option<Arc<Notify>>,
}

impl SeerrReply {
    fn json(body: Value) -> Self {
        Self {
            status: 200,
            content_type: Some("application/json"),
            body: body.to_string().into_bytes(),
            gate: None,
        }
    }

    fn status(status: u16, body: Value) -> Self {
        Self {
            status,
            content_type: Some("application/json"),
            body: body.to_string().into_bytes(),
            gate: None,
        }
    }

    fn empty(status: u16) -> Self {
        Self {
            status,
            content_type: None,
            body: Vec::new(),
            gate: None,
        }
    }

    fn text(status: u16, body: &str) -> Self {
        Self {
            status,
            content_type: Some("text/plain"),
            body: body.as_bytes().to_vec(),
            gate: None,
        }
    }

    fn gated(mut self, gate: Arc<Notify>) -> Self {
        self.gate = Some(gate);
        self
    }
}

struct SeerrSeen {
    method: String,
    path: String,
    query: String,
    api_key: String,
    body: String,
}

struct SeerrStub {
    url: String,
    seen: Arc<Mutex<Vec<SeerrSeen>>>,
    routes: Arc<Mutex<HashMap<(String, String), SeerrReply>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for SeerrStub {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn seerr_base_routes() -> Vec<(&'static str, SeerrReply)> {
    vec![
        (
            "GET /api/v1/status",
            SeerrReply::json(json!({ "version": "2.1.0", "commitTag": "v3.4.1" })),
        ),
        (
            "GET /api/v1/user",
            SeerrReply::json(json!({
                "pageInfo": { "pages": 1, "page": 1, "results": 1, "totalResults": 1 },
                "results": [{
                    "id": 1,
                    "username": "tetraslam",
                    "displayName": "tetraslam",
                    "jellyfinUserId": ME_DASHED,
                }]
            })),
        ),
        (
            "GET /api/v1/service/radarr",
            SeerrReply::json(json!([{
                "id": 0,
                "name": "Radarr",
                "isDefault": true,
                "is4k": false,
                "activeProfileId": 8,
                "activeDirectory": "/srv/media/library/movies",
                "apiKey": SEERR_UPSTREAM_SECRET,
            }])),
        ),
        (
            "GET /api/v1/service/radarr/0",
            SeerrReply::json(json!({
                "server": {
                    "id": 0,
                    "name": "Radarr",
                    "isDefault": true,
                    "is4k": false,
                    "activeProfileId": 8,
                    "activeDirectory": "/srv/media/library/movies",
                },
                "profiles": [{ "id": 8, "name": "Standard" }, { "id": 9, "name": "Cinema" }],
                "rootFolders": [{ "path": "/srv/media/library/movies" }],
                "apiKey": SEERR_UPSTREAM_SECRET,
            })),
        ),
        (
            "GET /api/v1/service/sonarr",
            SeerrReply::json(json!([{
                "id": 0,
                "name": "Sonarr",
                "isDefault": true,
                "is4k": false,
                "activeProfileId": 8,
                "activeDirectory": "/srv/media/library/shows",
                "apiKey": SEERR_UPSTREAM_SECRET,
            }])),
        ),
        (
            "GET /api/v1/service/sonarr/0",
            SeerrReply::json(json!({
                "server": {
                    "id": 0,
                    "name": "Sonarr",
                    "isDefault": true,
                    "is4k": false,
                    "activeProfileId": 8,
                    "activeDirectory": "/srv/media/library/shows",
                },
                "profiles": [{ "id": 8, "name": "Standard" }, { "id": 9, "name": "Cinema" }],
                "rootFolders": [{ "path": "/srv/media/library/shows" }],
                "apiKey": SEERR_UPSTREAM_SECRET,
            })),
        ),
    ]
}

impl SeerrStub {
    async fn start(extra: Vec<(&str, SeerrReply)>) -> Self {
        let routes = Arc::new(Mutex::new(HashMap::new()));
        {
            let mut map = routes.lock().unwrap();
            for (key, reply) in seerr_base_routes().into_iter().chain(extra) {
                let (method, path) = key.split_once(' ').expect("method and path");
                map.insert((method.to_owned(), path.to_owned()), reply);
            }
        }
        let seen = Arc::new(Mutex::new(Vec::new()));
        let app = {
            let routes = routes.clone();
            let seen = seen.clone();
            Router::new().fallback(move |req: Request<Body>| {
                let routes = routes.clone();
                let seen = seen.clone();
                async move {
                    let (parts, body) = req.into_parts();
                    let bytes = to_bytes(body, 1024 * 1024).await.unwrap();
                    let api_key = parts
                        .headers
                        .get("x-api-key")
                        .and_then(|h| h.to_str().ok())
                        .unwrap_or_default()
                        .to_string();
                    seen.lock().unwrap().push(SeerrSeen {
                        method: parts.method.to_string(),
                        path: parts.uri.path().to_string(),
                        query: parts.uri.query().unwrap_or_default().to_string(),
                        api_key,
                        body: String::from_utf8_lossy(&bytes).into_owned(),
                    });
                    let key = (parts.method.to_string(), parts.uri.path().to_string());
                    let reply = routes.lock().unwrap().get(&key).cloned();
                    match reply {
                        Some(reply) => {
                            if let Some(gate) = reply.gate {
                                gate.notified().await;
                            }
                            let mut builder =
                                axum::response::Response::builder().status(reply.status);
                            if let Some(content_type) = reply.content_type {
                                builder = builder.header(header::CONTENT_TYPE, content_type);
                            }
                            builder.body(Body::from(reply.body)).unwrap()
                        }
                        None => StatusCode::NOT_FOUND.into_response(),
                    }
                }
            })
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            url,
            seen,
            routes,
            task,
        }
    }

    fn set(&self, route: &str, reply: SeerrReply) {
        let (method, path) = route.split_once(' ').expect("method and path");
        self.routes
            .lock()
            .unwrap()
            .insert((method.to_owned(), path.to_owned()), reply);
    }

    fn count(&self, route: &str) -> usize {
        let (method, path) = route.split_once(' ').expect("method and path");
        let seen = self.seen.lock().unwrap();
        seen.iter()
            .filter(|r| r.method == method && r.path == path)
            .count()
    }

    fn seen(&self, route: &str) -> Vec<(String, String, String)> {
        let (method, path) = route.split_once(' ').expect("method and path");
        let seen = self.seen.lock().unwrap();
        seen.iter()
            .filter(|r| r.method == method && r.path == path)
            .map(|r| (r.query.clone(), r.api_key.clone(), r.body.clone()))
            .collect()
    }

    fn total(&self) -> usize {
        self.seen.lock().unwrap().len()
    }
}

async fn seerr_state(stub: &SeerrStub) -> TestState {
    let state = make_test_state();
    *state.jellyfin.write().await =
        Some(JellyfinClient::new(&stub.url, "jellyfin-fixture-key").unwrap());
    *state.user_id.write().await = Some(ME.into());
    {
        let mut cfg = state.config.write().await;
        cfg.ecosystem.seerr_url = Some(stub.url.clone());
        cfg.ecosystem.seerr_api_key = Some(SEERR_KEY.into());
    }
    state
}

fn add_tmdb_local(state: &TestState, id: &str, kind: &str, tmdb: &str) {
    let item = MediaItem {
        id: id.into(),
        name: format!("Local {tmdb}"),
        item_type: kind.into(),
        provider_ids: [("Tmdb".to_string(), tmdb.to_string())].into(),
        ..Default::default()
    };
    state
        .db
        .lock()
        .unwrap()
        .upsert_items_batch(&[item])
        .unwrap();
}

fn seerr_movie_detail(id: i64, media_status: Option<i32>, requests: Vec<Value>) -> Value {
    json!({
        "id": id,
        "mediaType": "movie",
        "title": "The Matrix",
        "tagline": "Welcome to the Real World.",
        "releaseDate": "1999-03-31",
        "overview": "A computer hacker learns the truth.",
        "posterPath": "/matrix.jpg",
        "backdropPath": "/matrix_bg.jpg",
        "voteAverage": 8.2,
        "runtime": 136,
        "status": "Released",
        "genres": [{ "name": "Action" }, { "name": "Science Fiction" }],
        "credits": {
            "cast": [{ "name": "Keanu Reeves" }],
            "crew": [{ "job": "Director", "name": "Lana Wachowski" }]
        },
        "mediaInfo": {
            "id": 9000 + id,
            "tmdbId": id,
            "status": media_status,
            "jellyfinMediaId": "wrong-upstream-jf-id",
            "requests": requests,
        }
    })
}

fn seerr_tv_detail(id: i64, seasons: &[(i32, Option<i32>)], requests: Vec<Value>) -> Value {
    let metadata: Vec<Value> = seasons
        .iter()
        .map(|(number, _)| {
            json!({
                "seasonNumber": number,
                "name": if *number == 0 { "Specials".to_string() } else { format!("Season {number}") },
                "episodeCount": 10,
                "airDate": "2020-01-01"
            })
        })
        .collect();
    let states: Vec<Value> = seasons
        .iter()
        .filter_map(|(number, status)| {
            status.map(|code| json!({ "seasonNumber": number, "status": code }))
        })
        .collect();
    json!({
        "id": id,
        "mediaType": "tv",
        "name": "Fixture Show",
        "firstAirDate": "2019-04-06",
        "posterPath": "/show.jpg",
        "seasons": metadata,
        "mediaInfo": {
            "id": 7000 + id,
            "tmdbId": id,
            "status": 4,
            "seasons": states,
            "requests": requests
        }
    })
}

#[allow(clippy::too_many_arguments)]
fn seerr_request_row(
    id: i64,
    kind: &str,
    tmdb_id: i64,
    request_status: i32,
    media_status: Option<i32>,
    owner_id: Option<i64>,
    owner_name: &str,
    seasons: &[i32],
) -> Value {
    let mut media = json!({
        "id": 9000 + id,
        "mediaType": kind,
        "tmdbId": tmdb_id,
        "status": media_status,
        "title": format!("Title {tmdb_id}"),
        "releaseDate": "2024-01-01",
        "posterPath": "/poster.jpg",
    });
    if kind == "tv" {
        media["firstAirDate"] = json!("2024-01-01");
        media["name"] = json!(format!("Title {tmdb_id}"));
        media.as_object_mut().unwrap().remove("title");
    }
    json!({
        "id": id,
        "status": request_status,
        "createdAt": "2026-12-01T12:00:00.000Z",
        "requestedBy": { "id": owner_id, "displayName": owner_name },
        "type": kind,
        "seasons": seasons.iter().map(|s| json!({ "seasonNumber": s })).collect::<Vec<_>>(),
        "media": media,
    })
}

fn seerr_created_summary(
    id: i64,
    kind: &str,
    tmdb_id: i64,
    request_status: i32,
    seasons: &[i32],
) -> Value {
    json!({
        "id": id,
        "status": request_status,
        "createdAt": "2026-12-29T08:00:00.000Z",
        "requestedBy": { "id": 1, "displayName": "tetraslam" },
        "seasons": seasons.iter().map(|s| json!({ "seasonNumber": s })).collect::<Vec<_>>(),
        "media": { "id": 9999, "tmdbId": tmdb_id, "status": 2, "mediaType": kind }
    })
}

#[tokio::test]
async fn seerr_status_reports_active_unlinked_and_disconnected_without_secrets() {
    let stub = SeerrStub::start(vec![]).await;
    let state = seerr_state(&stub).await;
    let app = api::router(state.clone());
    let (status, body) = json_resp(&app, get_req("/seerr/status")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["configured"], true);
    assert_eq!(body["active"], true);
    assert_eq!(body["version"], "2.1.0");
    assert_eq!(body["source"], "config");
    assert_eq!(body["seerr_user_id"], 1);
    assert!(body["error"].is_null());
    assert!(!body.to_string().contains(SEERR_KEY));
    let user = stub.seen("GET /api/v1/user");
    assert_eq!(user.len(), 1);
    assert_eq!(user[0].1, SEERR_KEY);

    // Unlinked: verified access but no Jellyfin account match.
    stub.set(
        "GET /api/v1/user",
        SeerrReply::json(json!({
            "pageInfo": { "pages": 1, "page": 1, "results": 1, "totalResults": 1 },
            "results": [{
                "id": 2,
                "username": "someone",
                "displayName": "someone",
                "jellyfinUserId": "33333333-3333-4333-8333-333333333333",
            }]
        })),
    );
    let unlinked = seerr_state(&stub).await;
    let app = api::router(unlinked.clone());
    let (status, body) = json_resp(&app, get_req("/seerr/status")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["configured"], true);
    assert!(body["seerr_user_id"].is_null());
    assert!(body["error"].as_str().unwrap().contains("linked"));
    assert!(!body.to_string().contains(SEERR_KEY));

    // Disconnected: status endpoint fails; public status alone never claims access.
    stub.set(
        "GET /api/v1/status",
        SeerrReply::status(500, json!({ "error": "boom" })),
    );
    let down = seerr_state(&stub).await;
    let app = api::router(down.clone());
    let (status, body) = json_resp(&app, get_req("/seerr/status")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["active"], false);
    assert!(body["version"].is_null());
    assert!(body["error"].as_str().unwrap().contains("500"));
    assert!(!body.to_string().contains(SEERR_KEY));
}

#[tokio::test]
async fn seerr_cached_requests_use_live_catalog_when_one_detail_fails() {
    let mut local = seerr_request_row(2, "movie", 604, 1, Some(2), Some(1), "me", &[]);
    let mut remote = seerr_request_row(1, "movie", 603, 1, Some(2), Some(1), "me", &[]);
    for row in [&mut local, &mut remote] {
        row["media"]["title"] = Value::Null;
        row["media"]["releaseDate"] = Value::Null;
    }
    remote["media"]["posterPath"] = Value::Null;
    let stub = SeerrStub::start(vec![
        (
            "GET /api/v1/request",
            SeerrReply::json(json!({"results": [local, remote]})),
        ),
        ("GET /api/v1/movie/604", SeerrReply::status(503, json!({}))),
        (
            "GET /api/v1/movie/603",
            SeerrReply::json(seerr_movie_detail(603, Some(2), vec![])),
        ),
    ])
    .await;
    let state = seerr_state(&stub).await;
    let app = api::router(state.clone());
    for name in ["Local title", "Updated title"] {
        state
            .db
            .lock()
            .unwrap()
            .upsert_items_batch(&[MediaItem {
                id: "local-604".into(),
                name: name.into(),
                item_type: "Movie".into(),
                production_year: Some(2003),
                provider_ids: [("Tmdb".into(), "604".into())].into(),
                ..Default::default()
            }])
            .unwrap();
        let (status, rows) = json_resp(&app, get_req("/seerr/requests?take=200")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(rows[0]["jellyfin_media_id"], "local-604");
        assert_eq!(rows[0]["title"], name);
        assert_eq!(rows[0]["year"], "2003");
        assert_eq!(
            rows[0]["poster_path"],
            "https://image.tmdb.org/t/p/w342/poster.jpg"
        );
        assert_eq!(rows[1]["title"], "The Matrix");
        assert_eq!(rows[1]["year"], "1999");
        assert_eq!(
            rows[1]["poster_path"],
            "https://image.tmdb.org/t/p/w342/matrix.jpg"
        );
    }
    for route in [
        "GET /api/v1/request",
        "GET /api/v1/movie/604",
        "GET /api/v1/movie/603",
    ] {
        assert_eq!(stub.seen(route).len(), 1);
    }
}

#[tokio::test]
async fn seerr_discover_search_detail_requests_and_profiles_enrich_from_local_catalog() {
    let stub = SeerrStub::start(vec![
        (
            "GET /api/v1/discover/trending",
            SeerrReply::json(json!({ "results": [
                { "id": 603, "mediaType": "movie", "title": "The Matrix", "releaseDate": "1999-03-31", "posterPath": "/matrix.jpg", "mediaInfo": { "status": 5, "jellyfinMediaId": "wrong" } },
                { "id": 10, "mediaType": "person", "name": "Keanu Reeves" }
            ] })),
        ),
        (
            "GET /api/v1/discover/movies",
            SeerrReply::json(json!({ "results": [
                { "id": 603, "mediaType": "movie", "title": "The Matrix", "releaseDate": "1999-03-31", "posterPath": "/matrix.jpg", "mediaInfo": { "status": 5 } }
            ] })),
        ),
        (
            "GET /api/v1/discover/tv",
            SeerrReply::json(json!({ "results": [
                { "id": 1399, "mediaType": "tv", "name": "Fixture Show", "firstAirDate": "2019-04-06", "posterPath": "/show.jpg", "mediaInfo": { "status": 2 } }
            ] })),
        ),
        (
            "GET /api/v1/discover/movies/upcoming",
            SeerrReply::json(json!({ "results": [
                { "id": 604, "mediaType": "movie", "title": "Upcoming", "releaseDate": "2027-01-01", "mediaInfo": {} }
            ] })),
        ),
        (
            "GET /api/v1/discover/tv/upcoming",
            SeerrReply::json(json!({ "results": [
                { "id": 1400, "mediaType": "tv", "name": "Future Show", "firstAirDate": "2027-02-02", "mediaInfo": {} }
            ] })),
        ),
        (
            "GET /api/v1/search",
            SeerrReply::json(json!({ "results": [
                { "id": 603, "mediaType": "movie", "title": "The Matrix", "releaseDate": "1999-03-31", "posterPath": "/matrix.jpg", "mediaInfo": { "status": 5, "jellyfinMediaId": "wrong" } },
                { "id": 10, "mediaType": "person", "name": "Keanu Reeves" },
                { "id": 1399, "mediaType": "tv", "name": "Fixture Show", "firstAirDate": "2019-04-06", "posterPath": "/show.jpg", "mediaInfo": { "status": 2 } }
            ] })),
        ),
        (
            "GET /api/v1/movie/603",
            SeerrReply::json(seerr_movie_detail(
                603,
                None,
                vec![json!({
                    "id": 7,
                    "status": 1,
                    "createdAt": "2026-12-01T00:00:00.000Z",
                    "requestedBy": { "id": 1, "displayName": "tetraslam" },
                    "seasons": []
                })],
            )),
        ),
        (
            "GET /api/v1/movie/603/similar",
            SeerrReply::json(json!({ "results": [
                { "id": 604, "mediaType": "movie", "title": "Similar", "posterPath": "/sim.jpg", "mediaInfo": { "status": 1 } }
            ] })),
        ),
        (
            "GET /api/v1/request",
            SeerrReply::json(json!({ "results": [
                seerr_request_row(102, "movie", 604, 2, Some(2), Some(1), "tetraslam", &[]),
                seerr_request_row(101, "movie", 603, 1, Some(2), Some(1), "tetraslam", &[]),
            ] })),
        ),
    ])
    .await;
    let state = seerr_state(&stub).await;
    add_tmdb_local(&state, "local-603", "Movie", "603");
    add_tmdb_local(&state, "local-604", "Movie", "604");
    add_tmdb_local(&state, "local-show", "Series", "1399");
    let app = api::router(state.clone());

    // Discover: all five shelves, local enrichment, no people, no secret leakage.
    let (status, discover) = json_resp(&app, get_req("/seerr/discover")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(discover["status"]["active"], true);
    assert_eq!(discover["trending"][0]["id"], 603);
    assert_eq!(discover["trending"][0]["jellyfin_media_id"], "local-603");
    assert_eq!(discover["trending"][0]["is_in_library"], true);
    assert_eq!(discover["trending"].as_array().unwrap().len(), 1);
    assert_eq!(discover["movies"][0]["jellyfin_media_id"], "local-603");
    assert_eq!(discover["tv"][0]["jellyfin_media_id"], "local-show");
    assert_eq!(
        discover["upcoming_movies"][0]["jellyfin_media_id"],
        "local-604"
    );
    assert_eq!(discover["upcoming_tv"][0]["jellyfin_media_id"], Value::Null);
    assert_eq!(discover["upcoming_tv"][0]["is_in_library"], false);
    assert!(!discover.to_string().contains(SEERR_KEY));
    let after_first = stub.total();
    let (status, cached) = json_resp(&app, get_req("/seerr/discover")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(cached, discover);
    assert_eq!(stub.total(), after_first, "bundle cached");
    add_tmdb_local(&state, "new-show", "Series", "1400");
    let (_, after_sync) = json_resp(&app, get_req("/seerr/discover")).await;
    assert_eq!(
        after_sync["upcoming_tv"][0]["jellyfin_media_id"],
        "new-show"
    );
    assert_eq!(after_sync["upcoming_tv"][0]["is_in_library"], true);
    assert_eq!(stub.total(), after_first, "sync must not refetch shelves");
    let (status, refreshed) = json_resp(&app, get_req("/seerr/discover?refresh=1")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(refreshed["trending"][0]["id"], 603);
    assert_eq!(stub.count("GET /api/v1/discover/trending"), 2);
    let (status, err) = json_resp(&app, get_req("/seerr/discover?refresh=maybe")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(err["code"], "invalid_input");

    // Direct search and shared local-first search.
    let (status, results) = json_resp(&app, get_req("/seerr/search?q=%20matrix%20")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(results.as_array().unwrap().len(), 2);
    assert_eq!(results[0]["id"], 603);
    assert_eq!(results[0]["jellyfin_media_id"], "local-603");
    assert_eq!(results[1]["id"], 1399);
    assert_eq!(results[1]["jellyfin_media_id"], "local-show");
    let search_seen = stub.seen("GET /api/v1/search");
    assert_eq!(search_seen.len(), 1);
    assert!(search_seen[0].0.contains("query=matrix"));
    assert!(search_seen[0].0.contains("page=1"));
    let before = stub.count("GET /api/v1/search");
    let (status, local) = json_resp(&app, get_req("/search?q=arriv&seerr=true")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(local["local"][0]["id"], "mov1");
    assert_eq!(local["seerr"][0]["id"], 603);
    assert!(local.get("seerr_error").is_none());
    let after_remote = stub.count("GET /api/v1/search");
    assert_eq!(after_remote, before + 1);
    let (status, local_only) = json_resp(&app, get_req("/search?q=arriv&seerr=false")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(local_only["seerr"], json!([]));
    assert_eq!(stub.count("GET /api/v1/search"), after_remote);
    let (status, blank) = json_resp(&app, get_req("/search?q=%20%20&seerr=true")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(blank["seerr"], json!([]));
    assert_eq!(stub.count("GET /api/v1/search"), after_remote);

    for path in [
        "/seerr/search?q=",
        "/seerr/search?q=%20%20",
        "/seerr/search?q=matrix&page=0",
        "/seerr/search?q=matrix&page=501",
        "/seerr/search?q=matrix&page=abc",
    ] {
        let (status, err) = json_resp(&app, get_req(path)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}");
        assert_eq!(err["code"], "invalid_input", "{path}");
    }
    let long_query = "x".repeat(257);
    let (status, err) = json_resp(&app, get_req(&format!("/seerr/search?q={long_query}"))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(err["code"], "invalid_input");
    assert_eq!(stub.count("GET /api/v1/search"), after_remote);

    // Detail + concurrent profiles, flat DTO plus profiles and similar enrichment.
    let (status, detail) = json_resp(&app, get_req("/seerr/detail/movie/603")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(detail["id"], 603);
    assert_eq!(detail["title"], "The Matrix");
    assert_eq!(detail["year"], "1999");
    assert_eq!(detail["runtime_mins"], 136);
    assert_eq!(detail["jellyfin_media_id"], "local-603");
    assert_eq!(detail["genres"][0], "Action");
    assert_eq!(detail["cast"][0], "Keanu Reeves");
    assert_eq!(detail["directors"][0], "Lana Wachowski");
    assert_eq!(detail["requests"][0]["id"], 7);
    assert_eq!(detail["requests"][0]["request_status"], 1);
    assert_eq!(detail["requests"][0]["can_remove"], true);
    assert_eq!(detail["similar"][0]["id"], 604);
    assert_eq!(detail["similar"][0]["jellyfin_media_id"], "local-604");
    assert_eq!(detail["similar"][0]["is_in_library"], true);
    assert_eq!(detail["profiles"].as_array().unwrap().len(), 2);
    assert_eq!(detail["profiles"][0]["server_id"], 0);
    assert_eq!(detail["profiles"][0]["profile_id"], 8);
    assert_eq!(detail["profiles"][0]["name"], "Standard");
    assert_eq!(detail["profiles"][0]["is_default"], true);
    assert_eq!(detail["profiles"][0]["is_4k"], false);
    assert_eq!(detail["profiles"][1]["is_default"], false);
    assert!(detail["profiles"][0].get("root_folder").is_none());
    assert!(detail.get("profiles_error").is_none());
    let detail_text = detail.to_string();
    assert!(!detail_text.contains("/srv/media"));
    assert!(!detail_text.contains(SEERR_UPSTREAM_SECRET));
    assert!(!detail_text.contains(SEERR_KEY));

    let before_invalid = stub.total();
    for path in [
        "/seerr/detail/person/603",
        "/seerr/detail/movie/0",
        "/seerr/detail/movie/-1",
        "/seerr/detail/movie/abc",
        "/seerr/detail/movie/1.5",
    ] {
        let (status, err) = json_resp(&app, get_req(path)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}");
        assert_eq!(err["code"], "invalid_input", "{path}");
    }
    assert_eq!(stub.total(), before_invalid);

    // Profiles route, both kinds, with root_folder suppressed.
    let (status, movie_profiles) = json_resp(&app, get_req("/seerr/profiles/movie")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(movie_profiles.as_array().unwrap().len(), 2);
    assert!(movie_profiles[0].get("root_folder").is_none());
    assert!(!movie_profiles.to_string().contains("/srv/media"));
    assert!(!movie_profiles.to_string().contains(SEERR_UPSTREAM_SECRET));
    let (status, tv_profiles) = json_resp(&app, get_req("/seerr/profiles/tv")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(tv_profiles.as_array().unwrap().len(), 2);
    let before_invalid = stub.total();
    for path in [
        "/seerr/profiles/person",
        "/seerr/profiles/Movie",
        "/seerr/profiles/movies",
    ] {
        let (status, err) = json_resp(&app, get_req(path)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}");
        assert_eq!(err["code"], "invalid_input");
    }
    assert_eq!(stub.total(), before_invalid);

    // Requests: newest-first rows, request IDs separate from TMDB IDs, local enrichment.
    let (status, rows) = json_resp(&app, get_req("/seerr/requests?filter=all&take=50")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(rows.as_array().unwrap().len(), 2);
    assert_eq!(rows[0]["id"], 102);
    assert_eq!(rows[0]["tmdb_id"], 604);
    assert_eq!(rows[0]["requested_by_id"], 1);
    assert_eq!(rows[0]["requested_by"], "tetraslam");
    assert_eq!(rows[0]["can_remove"], true);
    assert_eq!(rows[0]["jellyfin_media_id"], "local-604");
    assert!(rows[0]["download_progress"].is_null());
    assert_eq!(rows[1]["id"], 101);
    assert_eq!(rows[1]["jellyfin_media_id"], "local-603");
    let req_seen = stub.seen("GET /api/v1/request");
    assert_eq!(req_seen.len(), 1);
    assert!(req_seen[0].0.contains("take=50"));
    assert!(req_seen[0].0.contains("sort=added"));
    assert!(req_seen[0].0.contains("filter=all"));

    let (status, _) = json_resp(&app, get_req("/seerr/requests?filter=pending&take=2")).await;
    assert_eq!(status, StatusCode::OK);
    let req_seen = stub.seen("GET /api/v1/request");
    assert_eq!(req_seen.len(), 2);
    assert!(req_seen[1].0.contains("take=2"));
    assert!(req_seen[1].0.contains("filter=pending"));
    for path in [
        "/seerr/requests?filter=bogus",
        "/seerr/requests?take=0",
        "/seerr/requests?take=201",
        "/seerr/requests?take=abc",
    ] {
        let (status, err) = json_resp(&app, get_req(path)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}");
        assert_eq!(err["code"], "invalid_input");
    }
    assert_eq!(stub.seen("GET /api/v1/request").len(), 2);
}

#[tokio::test]
async fn seerr_detail_keeps_profiles_retryable_and_warns_safely() {
    let stub = SeerrStub::start(vec![
        (
            "GET /api/v1/movie/603",
            SeerrReply::json(seerr_movie_detail(603, None, vec![])),
        ),
        (
            "GET /api/v1/movie/603/similar",
            SeerrReply::json(json!({ "results": [] })),
        ),
        (
            "GET /api/v1/service/radarr",
            SeerrReply::status(500, json!({ "error": "boom" })),
        ),
    ])
    .await;
    let state = seerr_state(&stub).await;
    let app = api::router(state.clone());
    let (status, detail) = json_resp(&app, get_req("/seerr/detail/movie/603")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(detail["title"], "The Matrix");
    assert_eq!(detail["profiles"], json!([]));
    let warning = detail["profiles_error"].as_str().unwrap();
    assert!(warning.contains("500"));
    assert!(!warning.contains(SEERR_UPSTREAM_SECRET));
    assert!(!detail.to_string().contains(SEERR_KEY));

    // Success is cached; the failed profile fetch was not. Fixing the service retries it.
    stub.set(
        "GET /api/v1/service/radarr",
        SeerrReply::json(json!([{
            "id": 0,
            "isDefault": true,
            "is4k": false,
            "activeProfileId": 8,
            "activeDirectory": "/srv/media/library/movies",
        }])),
    );
    let (status, retried) = json_resp(&app, get_req("/seerr/detail/movie/603")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(retried["profiles"].as_array().unwrap().len(), 2);
    assert!(retried.get("profiles_error").is_none());
    assert_eq!(stub.count("GET /api/v1/movie/603"), 1, "detail cached");
    assert_eq!(stub.count("GET /api/v1/service/radarr"), 2);
}

#[tokio::test]
async fn seerr_search_failures_are_explicit_directly_and_reported_in_local_search() {
    let stub = SeerrStub::start(vec![(
        "GET /api/v1/search",
        SeerrReply::status(500, json!({ "error": format!("boom {SEERR_KEY}") })),
    )])
    .await;
    let state = seerr_state(&stub).await;
    let app = api::router(state.clone());

    let (status, err) = json_resp(&app, get_req("/seerr/search?q=matrix")).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(err["code"], "upstream_error");
    assert_eq!(err["error"], "Seerr returned HTTP 500");
    assert!(!err.to_string().contains(SEERR_KEY));
    assert!(!err.to_string().contains("boom"));

    let (status, body) = json_resp(&app, get_req("/search?q=arriv&seerr=true")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["local"][0]["id"], "mov1");
    assert_eq!(body["seerr"], json!([]));
    assert_eq!(body["seerr_error"], "Seerr returned HTTP 500");
    assert!(!body.to_string().contains(SEERR_KEY));
    let searches = stub.count("GET /api/v1/search");
    let (status, body) = json_resp(&app, get_req("/search?q=arriv&seerr=false")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["seerr"], json!([]));
    assert!(body.get("seerr_error").is_none());
    assert_eq!(stub.count("GET /api/v1/search"), searches);

    // Malformed upstream success is an explicit upstream failure, not empty success.
    stub.set("GET /api/v1/search", SeerrReply::text(200, "not json"));
    let fresh = seerr_state(&stub).await;
    let app = api::router(fresh.clone());
    let (status, err) = json_resp(&app, get_req("/seerr/search?q=matrix")).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(err["code"], "upstream_error");
    assert_eq!(err["error"], "Invalid Seerr response");
}

#[tokio::test]
async fn seerr_post_request_validates_fields_serializes_duplicates_and_emits_once() {
    let summary = seerr_created_summary(101, "movie", 603, 1, &[]);
    let stub = SeerrStub::start(vec![
        (
            "GET /api/v1/movie/603",
            SeerrReply::json(seerr_movie_detail(603, None, vec![])),
        ),
        (
            "POST /api/v1/request",
            SeerrReply::status(201, summary.clone()),
        ),
    ])
    .await;
    let state = seerr_state(&stub).await;
    let app = api::router(state.clone());

    // Warm the detail cache so the mutation invalidation is observable.
    let (status, _) = json_resp(&app, get_req("/seerr/detail/movie/603")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(stub.count("GET /api/v1/movie/603"), 1);

    let events = state.events.subscribe();
    let (status, created) = json_resp(
        &app,
        post_req(
            "/seerr/request",
            json!({ "media_type": "movie", "tmdb_id": 603, "root_folder": null }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["id"], 101);
    assert_eq!(created["request_status"], 1);
    assert_eq!(created["requested_by"], "tetraslam");
    assert!(created["can_remove"].as_bool().unwrap());
    let posts = stub.seen("POST /api/v1/request");
    assert_eq!(posts.len(), 1);
    assert_eq!(
        serde_json::from_str::<Value>(&posts[0].2).unwrap(),
        json!({ "mediaType": "movie", "mediaId": 603, "userId": 1 })
    );
    assert_eq!(posts[0].1, SEERR_KEY);
    assert!(!created.to_string().contains(SEERR_KEY));

    let mut events = events;
    let ev = tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ev.kind, "seerr.updated");
    assert_eq!(
        ev.payload,
        json!({ "action": "created", "request_id": 101 })
    );
    assert!(!ev.payload.to_string().contains(SEERR_KEY));
    assert!(
        tokio::time::timeout(Duration::from_millis(100), events.recv())
            .await
            .is_err()
    );

    // Mutation invalidated detail, so the next read goes upstream again.
    let (status, _) = json_resp(&app, get_req("/seerr/detail/movie/603")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(stub.count("GET /api/v1/movie/603"), 3);

    let before = stub.count("POST /api/v1/request");
    for body in [
        json!({ "media_type": "movie", "tmdb_id": 603, "user_id": 2 }),
        json!({ "media_type": "movie", "tmdb_id": 603, "root_folder": "/movies" }),
        json!({ "media_type": "movie", "tmdb_id": 603, "seasons": [1] }),
        json!({ "media_type": "person", "tmdb_id": 603 }),
        json!({ "media_type": "Movie", "tmdb_id": 603 }),
        json!({ "media_type": "movie", "tmdb_id": 0 }),
        json!({ "media_type": "movie", "tmdb_id": 603, "server_id": -1 }),
        json!({ "media_type": "movie", "tmdb_id": 603, "profile_id": 0 }),
        json!({ "media_type": "movie", "tmdb_id": 603, "seasons": [] }),
        json!({ "media_type": "tv", "tmdb_id": 1399, "seasons": [] }),
        json!({ "media_type": "tv", "tmdb_id": 1399, "seasons": [1, 1] }),
        json!({ "media_type": "tv", "tmdb_id": 1399, "seasons": [0] }),
        json!({ "tmdb_id": 603 }),
    ] {
        let (status, err) = json_resp(&app, post_req("/seerr/request", body.clone())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(err["code"], "invalid_input", "{body}");
        assert!(!err.to_string().contains(SEERR_KEY));
    }
    let (status, _) = json_resp(&app, post_req("/seerr/request", json!({ "bad": true }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(stub.count("POST /api/v1/request"), before);
}

#[tokio::test]
async fn seerr_tv_request_sorts_explicit_seasons_and_rejects_stale_choices() {
    let detail = seerr_tv_detail(
        1399,
        &[
            (0, Some(5)),
            (1, Some(5)),
            (2, Some(2)),
            (3, Some(1)),
            (4, Some(4)),
            (5, None),
        ],
        vec![json!({
            "id": 60,
            "status": 2,
            "createdAt": "2026-12-01T00:00:00.000Z",
            "requestedBy": { "id": 1, "displayName": "tetraslam" },
            "seasons": [{ "seasonNumber": 5 }]
        })],
    );
    let stub = SeerrStub::start(vec![
        ("GET /api/v1/tv/1399", SeerrReply::json(detail)),
        (
            "POST /api/v1/request",
            SeerrReply::status(201, seerr_created_summary(200, "tv", 1399, 1, &[3, 4])),
        ),
    ])
    .await;
    let state = seerr_state(&stub).await;
    let app = api::router(state.clone());

    let (status, created) = json_resp(
        &app,
        post_req(
            "/seerr/request",
            json!({ "media_type": "tv", "tmdb_id": 1399, "seasons": [4, 3] }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["id"], 200);
    assert_eq!(created["seasons"], json!([3, 4]));
    let posts = stub.seen("POST /api/v1/request");
    assert_eq!(posts.len(), 1);
    assert_eq!(
        serde_json::from_str::<Value>(&posts[0].2).unwrap(),
        json!({ "mediaType": "tv", "mediaId": 1399, "userId": 1, "seasons": [3, 4] })
    );

    for (body, expected) in [
        (
            json!({ "media_type": "tv", "tmdb_id": 1399, "seasons": [1] }),
            409,
        ),
        (
            json!({ "media_type": "tv", "tmdb_id": 1399, "seasons": [2] }),
            409,
        ),
        (
            json!({ "media_type": "tv", "tmdb_id": 1399, "seasons": [5] }),
            409,
        ),
        (
            json!({ "media_type": "tv", "tmdb_id": 1399, "seasons": [6] }),
            400,
        ),
    ] {
        let (status, err) = json_resp(&app, post_req("/seerr/request", body.clone())).await;
        assert_eq!(status.as_u16(), expected, "{body}: {err}");
    }
    assert_eq!(stub.count("POST /api/v1/request"), 1);
}

#[tokio::test]
async fn seerr_tv_request_omitted_seasons_requests_all_missing_regular_seasons() {
    let detail = seerr_tv_detail(
        1399,
        &[
            (0, Some(5)),
            (1, Some(5)),
            (2, Some(2)),
            (3, Some(1)),
            (4, Some(4)),
            (5, None),
        ],
        vec![json!({
            "id": 60,
            "status": 2,
            "createdAt": "2026-12-01T00:00:00.000Z",
            "requestedBy": { "id": 1, "displayName": "tetraslam" },
            "seasons": [{ "seasonNumber": 5 }]
        })],
    );
    let stub = SeerrStub::start(vec![
        ("GET /api/v1/tv/1399", SeerrReply::json(detail)),
        (
            "POST /api/v1/request",
            SeerrReply::status(201, seerr_created_summary(201, "tv", 1399, 1, &[3, 4])),
        ),
    ])
    .await;
    let state = seerr_state(&stub).await;
    let app = api::router(state.clone());
    let (status, created) = json_resp(
        &app,
        post_req(
            "/seerr/request",
            json!({ "media_type": "tv", "tmdb_id": 1399 }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["seasons"], json!([3, 4]));
    let posts = stub.seen("POST /api/v1/request");
    assert_eq!(posts.len(), 1);
    assert_eq!(
        serde_json::from_str::<Value>(&posts[0].2).unwrap(),
        json!({ "mediaType": "tv", "mediaId": 1399, "userId": 1, "seasons": [3, 4] })
    );
}

#[tokio::test]
async fn seerr_post_duplicate_creation_is_single_flight_and_disconnect_safe() {
    let gate = Arc::new(Notify::new());
    let stub = SeerrStub::start(vec![
        (
            "GET /api/v1/movie/603",
            SeerrReply::json(seerr_movie_detail(603, None, vec![])),
        ),
        (
            "POST /api/v1/request",
            SeerrReply::status(201, seerr_created_summary(101, "movie", 603, 1, &[]))
                .gated(gate.clone()),
        ),
    ])
    .await;
    let state = seerr_state(&stub).await;
    let app = api::router(state.clone());
    let mut events = state.events.subscribe();

    let first = {
        let app = app.clone();
        tokio::spawn(async move {
            json_resp(
                &app,
                post_req(
                    "/seerr/request",
                    json!({ "media_type": "movie", "tmdb_id": 603 }),
                ),
            )
            .await
        })
    };
    eventually("first POST reaches upstream", || {
        (stub.count("POST /api/v1/request") == 1).then_some(())
    })
    .await;
    let (status, err) = json_resp(
        &app,
        post_req(
            "/seerr/request",
            json!({ "media_type": "movie", "tmdb_id": 603 }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(err["code"], "conflict");
    assert_eq!(stub.count("POST /api/v1/request"), 1);

    // Dropping the first caller (disconnect) must not stop completion handling.
    first.abort();
    let _ = first.await;
    gate.notify_one();
    let ev = tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ev.kind, "seerr.updated");
    assert_eq!(ev.payload["action"], "created");
    assert_eq!(ev.payload["request_id"], 101);
    // The guard is released once the detached task finishes and cache was invalidated.
    stub.set(
        "POST /api/v1/request",
        SeerrReply::status(201, seerr_created_summary(102, "movie", 603, 1, &[])),
    );
    let (status, _) = json_resp(
        &app,
        post_req(
            "/seerr/request",
            json!({ "media_type": "movie", "tmdb_id": 603 }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(stub.count("POST /api/v1/request"), 2);
    let ev = tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ev.payload["request_id"], 102);
    assert!(
        tokio::time::timeout(Duration::from_millis(100), events.recv())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn seerr_write_conflicts_and_unlinked_requests_emit_nothing() {
    let stub = SeerrStub::start(vec![
        (
            "GET /api/v1/movie/603",
            SeerrReply::json(seerr_movie_detail(603, Some(5), vec![])),
        ),
        (
            "GET /api/v1/movie/604",
            SeerrReply::json(seerr_movie_detail(604, None, vec![])),
        ),
        (
            "POST /api/v1/request",
            SeerrReply::status(201, seerr_created_summary(101, "movie", 604, 1, &[])),
        ),
    ])
    .await;
    let state = seerr_state(&stub).await;
    let app = api::router(state.clone());
    let mut events = state.events.subscribe();

    let (status, err) = json_resp(
        &app,
        post_req(
            "/seerr/request",
            json!({ "media_type": "movie", "tmdb_id": 603 }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(err["code"], "conflict");
    assert_eq!(stub.count("POST /api/v1/request"), 0);
    assert!(
        tokio::time::timeout(Duration::from_millis(100), events.recv())
            .await
            .is_err()
    );

    // Malformed success is not a receipt, emits nothing, and evicts cached reads.
    stub.set(
        "GET /api/v1/movie/604",
        SeerrReply::json(seerr_movie_detail(604, None, vec![])),
    );
    stub.set(
        "POST /api/v1/request",
        SeerrReply::json(json!({ "unexpected": true })),
    );
    let (status, err) = json_resp(
        &app,
        post_req(
            "/seerr/request",
            json!({ "media_type": "movie", "tmdb_id": 604 }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(err["code"], "upstream_error");
    assert!(
        tokio::time::timeout(Duration::from_millis(100), events.recv())
            .await
            .is_err()
    );

    // Unlinked identity fails closed before any POST.
    stub.set(
        "GET /api/v1/user",
        SeerrReply::json(json!({
            "pageInfo": { "pages": 1, "page": 1, "results": 0, "totalResults": 0 },
            "results": []
        })),
    );
    let unlinked = seerr_state(&stub).await;
    let app = api::router(unlinked.clone());
    let before = stub.count("POST /api/v1/request");
    let (status, err) = json_resp(
        &app,
        post_req(
            "/seerr/request",
            json!({ "media_type": "movie", "tmdb_id": 604 }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(err["code"], "unlinked");
    assert_eq!(stub.count("POST /api/v1/request"), before);
}

#[tokio::test]
async fn seerr_delete_requires_fresh_owned_pending_or_approved_request() {
    let stub = SeerrStub::start(vec![
        ("DELETE /api/v1/request/101", SeerrReply::empty(204)),
        (
            "GET /api/v1/request",
            SeerrReply::json(json!({ "results": [
                seerr_request_row(101, "movie", 603, 1, Some(2), Some(1), "tetraslam", &[])
            ] })),
        ),
    ])
    .await;

    let state = seerr_state(&stub).await;
    let app = api::router(state.clone());
    let mut events = state.events.subscribe();
    let (status, body) = json_resp(&app, delete_req("/seerr/request/101")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({ "id": 101, "cancelled": true }));
    let deletes = stub.seen("DELETE /api/v1/request/101");
    assert_eq!(deletes.len(), 1);
    assert_eq!(deletes[0].1, SEERR_KEY);
    assert!(deletes[0].2.is_empty());
    let list = stub.seen("GET /api/v1/request");
    assert!(list[0].0.contains("take=100"));
    assert!(list[0].0.contains("filter=all"));
    let ev = tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ev.kind, "seerr.updated");
    assert_eq!(
        ev.payload,
        json!({ "action": "cancelled", "request_id": 101 })
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(100), events.recv())
            .await
            .is_err()
    );

    // Approved, partial, and pending media requests owned by the linked account are removable.
    for (request_status, media_status) in [(1, None), (1, Some(1)), (2, Some(2)), (2, Some(4))] {
        stub.set(
            "GET /api/v1/request",
            SeerrReply::json(json!({ "results": [
                seerr_request_row(101, "movie", 603, request_status, media_status, Some(1), "tetraslam", &[])
            ] })),
        );
        let fresh = seerr_state(&stub).await;
        let app = api::router(fresh.clone());
        let before = stub.count("DELETE /api/v1/request/101");
        let (status, body) = json_resp(&app, delete_req("/seerr/request/101")).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "{request_status}/{media_status:?}: {body}"
        );
        assert_eq!(stub.count("DELETE /api/v1/request/101"), before + 1);
    }

    let cases: Vec<(&str, Value, u16, &str)> = vec![
        (
            "available",
            seerr_request_row(101, "movie", 603, 1, Some(5), Some(1), "tetraslam", &[]),
            409,
            "conflict",
        ),
        (
            "foreign owner",
            seerr_request_row(101, "movie", 603, 1, Some(2), Some(2), "bob", &[]),
            403,
            "forbidden",
        ),
        (
            "missing owner",
            {
                let mut row = seerr_request_row(101, "movie", 603, 1, Some(2), None, "", &[]);
                row["requestedBy"] = json!({});
                row
            },
            403,
            "forbidden",
        ),
        (
            "unknown request",
            seerr_request_row(999, "movie", 603, 1, Some(2), Some(1), "tetraslam", &[]),
            404,
            "not_found",
        ),
    ];
    for (label, row, expected, code) in cases {
        stub.set(
            "GET /api/v1/request",
            SeerrReply::json(json!({ "results": [row] })),
        );
        let fresh = seerr_state(&stub).await;
        let app = api::router(fresh.clone());
        let before = stub.count("DELETE /api/v1/request/101");
        let (status, err) = json_resp(&app, delete_req("/seerr/request/101")).await;
        assert_eq!(status.as_u16(), expected, "{label}: {err}");
        assert_eq!(err["code"], code, "{label}: {err}");
        assert_eq!(stub.count("DELETE /api/v1/request/101"), before, "{label}");
        assert!(!err.to_string().contains(SEERR_KEY));
    }

    // Invalid request IDs never touch Seerr.
    let before_total = stub.total();
    for path in [
        "/seerr/request/0",
        "/seerr/request/-1",
        "/seerr/request/abc",
        "/seerr/request/1.5",
    ] {
        let (status, err) = json_resp(&app, delete_req(path)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}");
        assert_eq!(err["code"], "invalid_input", "{path}");
    }
    assert_eq!(stub.total(), before_total);

    // Unlinked identity refuses deletion without a DELETE attempt.
    stub.set(
        "GET /api/v1/user",
        SeerrReply::json(json!({
            "pageInfo": { "pages": 1, "page": 1, "results": 0, "totalResults": 0 },
            "results": []
        })),
    );
    let unlinked = seerr_state(&stub).await;
    let app = api::router(unlinked.clone());
    let before = stub.count("DELETE /api/v1/request/101");
    let (status, err) = json_resp(&app, delete_req("/seerr/request/101")).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(err["code"], "unlinked");
    assert_eq!(stub.count("DELETE /api/v1/request/101"), before);

    // Upstream delete conflict maps to 409 and emits nothing.
    stub.set("GET /api/v1/user", seerr_base_user());
    stub.set(
        "GET /api/v1/request",
        SeerrReply::json(json!({ "results": [
            seerr_request_row(101, "movie", 603, 1, Some(2), Some(1), "tetraslam", &[])
        ] })),
    );
    stub.set(
        "DELETE /api/v1/request/101",
        SeerrReply::status(409, json!({ "error": "race" })),
    );
    let conflict = seerr_state(&stub).await;
    let app = api::router(conflict.clone());
    let mut events = conflict.events.subscribe();
    let (status, err) = json_resp(&app, delete_req("/seerr/request/101")).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(err["code"], "conflict");
    assert!(
        tokio::time::timeout(Duration::from_millis(100), events.recv())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn seerr_duplicate_cancel_is_single_flight() {
    let gate = Arc::new(Notify::new());
    let stub = SeerrStub::start(vec![
        (
            "GET /api/v1/request",
            SeerrReply::json(json!({ "results": [
                seerr_request_row(101, "movie", 603, 1, Some(2), Some(1), "tetraslam", &[])
            ] })),
        ),
        (
            "DELETE /api/v1/request/101",
            SeerrReply::empty(204).gated(gate.clone()),
        ),
    ])
    .await;
    let state = seerr_state(&stub).await;
    let app = api::router(state.clone());
    let first = {
        let app = app.clone();
        tokio::spawn(async move { json_resp(&app, delete_req("/seerr/request/101")).await })
    };
    eventually("first DELETE reaches upstream", || {
        (stub.count("DELETE /api/v1/request/101") == 1).then_some(())
    })
    .await;
    let (status, err) = json_resp(&app, delete_req("/seerr/request/101")).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(err["code"], "conflict");
    assert_eq!(stub.count("DELETE /api/v1/request/101"), 1);
    gate.notify_one();
    let (status, body) = first.await.unwrap();
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "id": 101, "cancelled": true }));
}

fn delete_req(uri: &str) -> Request<Body> {
    Request::delete(uri).body(Body::empty()).unwrap()
}

fn seerr_base_user() -> SeerrReply {
    SeerrReply::json(json!({
        "pageInfo": { "pages": 1, "page": 1, "results": 1, "totalResults": 1 },
        "results": [{
            "id": 1,
            "username": "tetraslam",
            "displayName": "tetraslam",
            "jellyfinUserId": ME_DASHED,
        }]
    }))
}

#[tokio::test]
async fn seerr_image_route_rejects_encoded_traversal_before_network() {
    let state = make_test_state();
    let app = api::router(state.clone());
    for path in [
        "/seerr/image",
        "/seerr/image/",
        "/seerr/image/w342",
        "/seerr/image/w342/../secret.jpg",
        "/seerr/image/w342/%2e%2e%2fsecret.jpg",
        "/seerr/image/w999/matrix.jpg",
        "/seerr/image/w342/matrix.exe",
        "/seerr/image/w342/matrix.jpg?x=1",
    ] {
        let resp = app.clone().oneshot(get_req(path)).await.unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{path}");
        let body = to_bytes(resp.into_body(), 4096).await.unwrap();
        let value: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["code"], "invalid_image", "{path}");
    }
}

// ---- Batch 2: merged segments, previews, favorites and Seerr arrivals ----

#[tokio::test]
async fn item_detail_and_segments_merge_server_and_inferred_chapters() {
    const WITH_SERVER: &str = "22222222222222222222222222222222";
    const NO_SERVER: &str = "33333333333333333333333333333333";
    let upstream = Upstream::start(Router::new().route(
        "/MediaSegments/{id}",
        get(|Path(id): Path<String>| async move {
            if id != WITH_SERVER {
                return axum::Json(json!({ "Items": [] }));
            }
            axum::Json(json!({
                "Items": [
                    {
                        "Id": "srv-intro",
                        "Type": "Intro",
                        "StartTicks": 600_000_000_i64,
                        "EndTicks": 1_500_000_000_i64,
                    },
                    {
                        "Id": "srv-recap",
                        "Type": "Recap",
                        "StartTicks": 2_000_000_000_i64,
                        "EndTicks": 2_300_000_000_i64,
                    },
                ]
            }))
        }),
    ))
    .await;
    let state = make_test_state();
    upstream.attach(&state).await;
    let episode = |id: &str| MediaItem {
        id: id.into(),
        name: "Episode 1".into(),
        item_type: "Episode".into(),
        library_id: Some("lib-shows".into()),
        library_name: Some("Shows".into()),
        series_id: Some("ser-anime".into()),
        series_name: Some("Anime".into()),
        season_number: Some(1),
        episode_number: Some(1),
        runtime_secs: 1440.0,
        genres: vec!["Anime".into()],
        chapters: vec![
            Chapter {
                start_secs: 100.0,
                name: "OP".into(),
            },
            Chapter {
                start_secs: 190.0,
                name: "Part A".into(),
            },
            Chapter {
                start_secs: 1300.0,
                name: "Ending".into(),
            },
        ],
        streams: vec![MediaStream {
            index: 1,
            stream_type: "Audio".into(),
            codec: "aac".into(),
            language: Some("jpn".into()),
            ..Default::default()
        }],
        ..Default::default()
    };
    state
        .db
        .lock()
        .unwrap()
        .upsert_items_batch(&[episode(WITH_SERVER), episode(NO_SERVER)])
        .unwrap();
    let app = api::router(state.clone());

    // Server kinds win; the unmatched inferred outro still fills the gap.
    let (status, detail) = json_resp(&app, get_req(&format!("/items/{WITH_SERVER}"))).await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    let segments = detail["item"]["segments"].as_array().unwrap().clone();
    let summary: Vec<(&str, f64, &str)> = segments
        .iter()
        .map(|s| {
            (
                s["kind"].as_str().unwrap(),
                s["start_secs"].as_f64().unwrap(),
                s["source"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        vec![
            ("Intro", 60.0, "jellyfin"),
            ("Recap", 200.0, "jellyfin"),
            ("Outro", 1300.0, "chapter"),
        ]
    );
    assert_eq!(segments.iter().filter(|s| s["kind"] == "Intro").count(), 1);
    let (status, direct) =
        json_resp(&app, get_req(&format!("/items/{WITH_SERVER}/segments"))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(direct, Value::Array(segments));

    // Without server segments the same chapter inference is returned by both routes.
    let (status, detail) = json_resp(&app, get_req(&format!("/items/{NO_SERVER}"))).await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    let inferred = detail["item"]["segments"].as_array().unwrap().clone();
    let summary: Vec<(&str, f64, f64, &str)> = inferred
        .iter()
        .map(|s| {
            (
                s["kind"].as_str().unwrap(),
                s["start_secs"].as_f64().unwrap(),
                s["end_secs"].as_f64().unwrap(),
                s["source"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        vec![
            ("Intro", 100.0, 190.0, "chapter"),
            ("Outro", 1300.0, 1440.0, "chapter"),
        ]
    );
    let (status, direct) = json_resp(&app, get_req(&format!("/items/{NO_SERVER}/segments"))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(direct, Value::Array(inferred));
    upstream.assert_header_auth_only();
}

#[tokio::test]
async fn favorite_post_persists_and_filters_library_and_home() {
    let favorite_path = format!("/Users/{ME}/FavoriteItems/mov1");
    let upstream = Upstream::start(Router::new().route(
        &favorite_path,
        post(|| async { axum::Json(json!({})) }).delete(|| async { StatusCode::NO_CONTENT }),
    ))
    .await;
    let state = make_test_state();
    {
        let mut config = state.config.write().await;
        config.ecosystem.seerr_url = Some(upstream.url.clone());
        config.ecosystem.seerr_api_key = Some("fixture".into());
    }
    let mut other = stored(&state, "mov1");
    other.id = "mov2".into();
    other.name = "Amélie".into();
    other.provider_ids.clear();
    state
        .db
        .lock()
        .unwrap()
        .upsert_items_batch(&[other])
        .unwrap();
    upstream.attach(&state).await;
    let app = api::router(state.clone());

    let (status, _) = json_resp(
        &app,
        post_req("/items/mov1/favorite", json!({ "value": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(stored(&state, "mov1").is_favorite);

    let (status, favorites) =
        json_resp(&app, get_req("/libraries/lib-movies/items?favorites=true")).await;
    assert_eq!(status, StatusCode::OK);
    let ids: Vec<&str> = favorites
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["mov1"]);
    let (_, all) = json_resp(&app, get_req("/libraries/lib-movies/items")).await;
    assert_eq!(all.as_array().unwrap().len(), 2);

    let (status, home) = json_resp(&app, get_req("/home")).await;
    assert_eq!(status, StatusCode::OK);
    let shelf: Vec<&str> = home["favorites"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["id"].as_str().unwrap())
        .collect();
    assert_eq!(shelf, ["mov1"]);

    // Setting false clears it again; the body is strict.
    let (status, _) = json_resp(
        &app,
        post_req("/items/mov1/favorite", json!({ "value": false })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(!stored(&state, "mov1").is_favorite);
    let writes: Vec<_> = upstream
        .lines()
        .into_iter()
        .filter(|line| line.contains("FavoriteItems"))
        .collect();
    assert_eq!(
        writes,
        [
            format!("POST {favorite_path}"),
            format!("DELETE {favorite_path}")
        ]
    );
    let (_, favorites) =
        json_resp(&app, get_req("/libraries/lib-movies/items?favorites=true")).await;
    assert!(favorites.as_array().unwrap().is_empty());
    for body in [json!({}), json!({ "value": true, "extra": 1 })] {
        let (status, _) = json_resp(&app, post_req("/items/mov1/favorite", body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    let (status, _) = json_resp(
        &app,
        post_req("/items/missing/favorite", json!({ "value": true })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn preview_rejects_bad_input_and_unknown_items() {
    let upstream = Upstream::start(Router::new()).await;
    let state = make_test_state();
    add_media_ids(&state);
    upstream.attach(&state).await;
    let app = api::router(state.clone());

    let mut bad = vec![
        "/items//preview?t=1".to_string(),
        "/items/mov1/preview?t=1".to_string(),
        "/items/11112222-3333-4444-5555-666677778888/preview?t=1".to_string(),
        format!("/items/{MOVIE}/preview"),
        format!("/items/{MOVIE}/preview?t="),
    ];
    for t in ["abc", "-1", "-0.0", "NaN", "inf", "-inf", "1e999"] {
        bad.push(format!("/items/{MOVIE}/preview?t={t}"));
    }
    for uri in bad {
        let (status, body) = json_resp(&app, get_req(&uri)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}: {body}");
    }
    assert!(
        upstream.lines().is_empty(),
        "invalid preview input went upstream"
    );

    let unknown = "00000000000000000000000000000000";
    let (status, body) = json_resp(&app, get_req(&format!("/items/{unknown}/preview?t=12"))).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(body["error"].as_str().unwrap().contains("not found"));
}

#[tokio::test]
async fn seerr_arrived_fires_once_when_unmatched_active_request_lands_locally() {
    let linked = seerr_request_row(501, "movie", 604, 2, Some(3), Some(1), "tetraslam", &[]);
    let other = seerr_request_row(502, "movie", 999, 2, Some(3), Some(2), "bob", &[]);
    let stub = SeerrStub::start(vec![(
        "GET /api/v1/request",
        SeerrReply::json(json!({ "results": [linked, other.clone()] })),
    )])
    .await;
    let state = seerr_state(&stub).await;
    let app = api::router(state.clone());

    // First observation: the linked request is active and has no local match yet.
    let (status, rows) = json_resp(&app, get_req("/seerr/requests?filter=all&take=200")).await;
    assert_eq!(status, StatusCode::OK, "{rows}");
    assert_eq!(rows.as_array().unwrap().len(), 2);

    // Available arrives before catalog sync sees the title. The pending arrival survives.
    let available = seerr_request_row(501, "movie", 604, 5, Some(5), Some(1), "tetraslam", &[]);
    stub.set(
        "GET /api/v1/request",
        SeerrReply::json(json!({ "results": [available, other] })),
    );
    let (status, _) = json_resp(&app, get_req("/seerr/requests?filter=available&take=200")).await;
    assert_eq!(status, StatusCode::OK);

    let local = |id: &str, name: &str, tmdb: &str, year: i32| MediaItem {
        id: id.into(),
        name: name.into(),
        item_type: "Movie".into(),
        provider_ids: [("Tmdb".to_string(), tmdb.to_string())].into(),
        production_year: Some(year),
        ..Default::default()
    };
    state
        .db
        .lock()
        .unwrap()
        .upsert_items_batch(&[
            local("local-604", "The Matrix", "604", 1999),
            local("local-999", "Other Account", "999", 2001),
        ])
        .unwrap();
    let upstream = Upstream::start(Router::new().route(
        "/Users/{id}/Views",
        get(|| async { axum::Json(json!({ "Items": [] })) }),
    ))
    .await;
    *state.jellyfin.write().await = Some(JellyfinClient::new(&upstream.url, TOKEN).unwrap());
    let mut events = state.events.subscribe();
    assert_eq!(sync::sync_all(state.clone()).await.unwrap(), 0);

    let mut arrived = Vec::new();
    while let Ok(event) = events.try_recv() {
        if event.kind == "seerr.arrived" {
            arrived.push(event.payload);
        }
    }
    assert_eq!(
        arrived,
        [json!({
            "item_id": "local-604",
            "title": "The Matrix",
            "media_type": "movie",
            "year": 1999,
        })]
    );

    // A second sync never repeats the arrival.
    assert_eq!(sync::sync_all(state.clone()).await.unwrap(), 0);
    while let Ok(event) = events.try_recv() {
        assert_ne!(event.kind, "seerr.arrived");
    }
    upstream.assert_header_auth_only();
}

#[tokio::test]
async fn home_from_requests_lists_linked_user_unwatched_local_items() {
    let linked = seerr_request_row(601, "movie", 604, 2, Some(3), Some(1), "tetraslam", &[]);
    let watched = seerr_request_row(603, "movie", 606, 2, Some(3), Some(1), "tetraslam", &[]);
    let other = seerr_request_row(602, "movie", 605, 2, Some(3), Some(2), "bob", &[]);
    let stub = SeerrStub::start(vec![(
        "GET /api/v1/request",
        SeerrReply::json(json!({ "results": [linked, watched, other] })),
    )])
    .await;
    let state = seerr_state(&stub).await;
    let item = |id: &str, tmdb: &str, played: bool| {
        let mut item = MediaItem {
            id: id.into(),
            name: format!("Local {tmdb}"),
            item_type: "Movie".into(),
            provider_ids: [("Tmdb".to_string(), tmdb.to_string())].into(),
            ..Default::default()
        };
        item.played = played;
        item
    };
    state
        .db
        .lock()
        .unwrap()
        .upsert_items_batch(&[
            item("local-604", "604", false),
            item("local-605", "605", false),
            item("local-606", "606", true),
        ])
        .unwrap();
    let app = api::router(state.clone());
    let mut events = state.events.subscribe();

    let (status, _) = json_resp(&app, get_req("/home")).await;
    assert_eq!(status, StatusCode::OK);
    // Cold home warms the linked request list in the background.
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let event = events.recv().await.unwrap();
            if event.kind == "home.updated" {
                break;
            }
        }
    })
    .await
    .expect("home request warm");

    let (status, home) = json_resp(&app, get_req("/home")).await;
    assert_eq!(status, StatusCode::OK, "{home}");
    let ids: Vec<&str> = home["from_requests"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["local-604"]);

    // A warm cache serves Home without another upstream request list read.
    let requests = stub.count("GET /api/v1/request");
    let (status, _) = json_resp(&app, get_req("/home")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(stub.count("GET /api/v1/request"), requests);
}

#[tokio::test]
async fn watch_seerr_does_no_network_while_no_request_is_active() {
    let stub = SeerrStub::start(vec![(
        "GET /api/v1/request",
        SeerrReply::json(json!({ "results": [] })),
    )])
    .await;
    let state = seerr_state(&stub).await;
    let before = stub.total();
    let watcher = tokio::spawn(sync::watch_seerr(state.clone()));
    // The first interval tick is immediate, so an idle watcher exercises the
    // same guard as each subsequent 25-second tick.
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(stub.total(), before, "inactive watcher called Seerr");
    watcher.abort();
    let _ = watcher.await;
}
