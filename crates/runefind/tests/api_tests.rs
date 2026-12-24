//! Integration tests for the `runefind` HTTP/SSE API, catalog sync, artwork cache and live
//! Jellyfin updates. Requests go straight to the router, and Jellyfin is a stub on a
//! kernel-assigned loopback port. Nothing here touches the user's config, database or server.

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
use runefin_core::models::{LibraryView, MediaItem, MediaStream, PersonCredit, TrackDecision};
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
