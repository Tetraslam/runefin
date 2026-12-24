use std::convert::Infallible;
use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use futures_util::Stream;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_stream::StreamExt;
use tokio_stream::wrappers::BroadcastStream;
use tower_http::cors::CorsLayer;

use runefin_core::config::Config;
use runefin_core::decider;
use runefin_core::ecosystem;
use runefin_core::models::{
    AdminOverview, AudioDeviceInfo, ClipExportRequest, PersonPayload, PlaybackSnapshot,
    RemoteSearchResult, TrackDecision,
};

use crate::AppState;

pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/events", get(events_sse))
        .route("/sync", post(trigger_sync))
        .route("/config", get(get_config).post(update_config))
        // Catalog & Browsing
        .route("/home", get(get_home))
        .route("/libraries", get(get_libraries))
        .route("/libraries/{id}/items", get(get_library_items))
        .route("/search", get(search_items))
        .route("/items/{id}", get(get_item_detail))
        .route("/items/{id}/prewarm", post(post_prewarm))
        .route("/items/{id}/played", post(post_played))
        .route("/items/{id}/favorite", post(post_favorite))
        .route("/items/{id}/segments", get(get_item_segments))
        .route("/items/{id}/artwork/{kind}", get(get_artwork))
        .route("/people/{name}", get(get_person))
        .route("/studios/{name}", get(get_studio))
        .route("/room-filter", post(post_room_filter))
        // Track Brain & Preferences
        .route("/tracks/{id}/decide", get(get_track_decision))
        .route("/tracks/{id}/override", post(post_track_override))
        .route(
            "/prefs/sub-delay/{id}",
            get(get_sub_delay).post(post_sub_delay),
        )
        .route(
            "/prefs/speed/{key}",
            get(get_library_speed).post(post_library_speed),
        )
        // Live Playback & Agent Control Bridge
        .route("/playback", get(get_playback))
        .route("/playback/state", post(post_playback_state))
        .route("/playback/command", post(post_playback_command))
        .route("/playback/progress", post(post_playback_progress))
        .route(
            "/audio-devices",
            get(get_audio_devices).post(post_audio_devices),
        )
        // Cross-Library Queue
        .route("/queue", get(get_queue).post(post_queue_add))
        .route("/queue/{id}", delete(delete_queue_entry))
        .route("/queue/clear", post(post_queue_clear))
        .route("/queue/next", post(post_queue_next))
        // Offline Downloads & Stream Proxy
        .route("/downloads", get(get_downloads))
        .route(
            "/downloads/{id}",
            post(post_download_add).delete(delete_download),
        )
        .route("/proxy/stream/{id}", get(crate::proxy::stream_handler))
        // Clips & Ecosystem
        .route("/clips/export", post(post_clip_export))
        .route("/seerr/search", get(get_seerr_search))
        .route("/seerr/request", post(post_seerr_request))
        .route("/mal/sync", post(post_mal_sync))
        // Remote Sessions (Cast) & SyncPlay
        .route("/sessions", get(get_sessions))
        .route("/cast/{session_id}/play", post(post_cast_play))
        .route("/cast/{session_id}/playstate", post(post_cast_playstate))
        .route("/cast/{session_id}/message", post(post_cast_message))
        .route("/syncplay", get(get_syncplay))
        .route("/syncplay/new", post(post_syncplay_new))
        .route("/syncplay/join", post(post_syncplay_join))
        .route("/syncplay/leave", post(post_syncplay_leave))
        .route("/syncplay/play", post(post_syncplay_play))
        .route("/syncplay/pause", post(post_syncplay_pause))
        .route("/syncplay/seek", post(post_syncplay_seek))
        // Full Native Admin Workspace API
        .route("/admin/overview", get(get_admin_overview))
        .route("/admin/scan", post(post_admin_scan))
        .route("/admin/tasks", get(get_admin_tasks))
        .route("/admin/tasks/{id}/run", post(post_admin_task_run))
        .route("/admin/tasks/{id}/stop", post(post_admin_task_stop))
        .route(
            "/admin/users",
            get(get_admin_users).post(post_admin_user_create),
        )
        .route("/admin/users/{id}", delete(delete_admin_user))
        .route("/admin/users/{id}/policy", post(post_admin_user_policy))
        .route(
            "/admin/api-keys",
            get(get_admin_api_keys).post(post_admin_api_key_create),
        )
        .route("/admin/api-keys/{key}", delete(delete_admin_api_key))
        .route("/admin/plugins", get(get_admin_plugins))
        .route("/admin/logs", get(get_admin_logs))
        .route("/admin/logs/{name}", get(get_admin_log_read))
        .route("/admin/identify/search", post(post_admin_identify_search))
        .route(
            "/admin/identify/apply/{id}",
            post(post_admin_identify_apply),
        )
        .route("/admin/items/{id}/refresh", post(post_admin_item_refresh))
        .layer(CorsLayer::permissive())
        .with_state(state)
}

fn api_err(err: impl std::fmt::Display) -> Response {
    (
        StatusCode::BAD_GATEWAY,
        Json(json!({ "error": err.to_string() })),
    )
        .into_response()
}

fn bad_req(msg: impl Into<String>) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({ "error": msg.into() })),
    )
        .into_response()
}

async fn health(State(state): State<Arc<AppState>>) -> Json<Value> {
    let connected = state.jellyfin.read().await.is_some();
    let last_sync = state
        .db
        .lock()
        .ok()
        .and_then(|db| db.get_meta("last_sync_epoch_ms"))
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0);
    Json(json!({
        "ok": true,
        "service": "runefind",
        "version": env!("CARGO_PKG_VERSION"),
        "jellyfin_configured": connected,
        "last_sync_epoch_ms": last_sync,
    }))
}

async fn events_sse(
    State(state): State<Arc<AppState>>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let rx = state.events.subscribe();
    let stream = BroadcastStream::new(rx).filter_map(|msg| match msg {
        Ok(ev) => {
            let data = serde_json::to_string(&ev).unwrap_or_default();
            Some(Ok(Event::default().event(ev.kind).data(data)))
        }
        Err(_) => None,
    });
    Sse::new(stream).keep_alive(KeepAlive::default())
}

async fn trigger_sync(State(state): State<Arc<AppState>>) -> Response {
    match crate::sync::sync_all(state).await {
        Ok(n) => Json(json!({ "ok": true, "synced_items": n })).into_response(),
        Err(e) => api_err(e),
    }
}

async fn get_config(State(state): State<Arc<AppState>>) -> Json<Config> {
    let mut cfg = state.config.read().await.clone();
    // Never leak resolved secrets raw in default GET; keep masked indicator if present.
    if cfg.jellyfin_api_key.is_some() {
        cfg.jellyfin_api_key = Some("••••".into());
    }
    if cfg.decider.key.is_some() {
        cfg.decider.key = Some("••••".into());
    }
    Json(cfg)
}

async fn update_config(
    State(state): State<Arc<AppState>>,
    Json(mut incoming): Json<Config>,
) -> Response {
    let mut current = state.config.write().await;
    if incoming.jellyfin_api_key.as_deref() == Some("••••") {
        incoming.jellyfin_api_key = current.jellyfin_api_key.clone();
    }
    if incoming.decider.key.as_deref() == Some("••••") {
        incoming.decider.key = current.decider.key.clone();
    }
    if let Err(e) = incoming.save() {
        return api_err(e);
    }
    *current = incoming.clone();
    drop(current);
    state.emit("config.updated", json!({}));
    Json(json!({ "ok": true })).into_response()
}

// ---- Catalog ----

async fn get_home(State(state): State<Arc<AppState>>) -> Response {
    let offline = state.jellyfin.read().await.is_none();
    match state
        .db
        .lock()
        .map_err(|_| anyhow::anyhow!("db lock"))
        .and_then(|db| db.home_payload(offline))
    {
        Ok(p) => Json(p).into_response(),
        Err(e) => api_err(e),
    }
}

async fn get_libraries(State(state): State<Arc<AppState>>) -> Response {
    match state
        .db
        .lock()
        .map_err(|_| anyhow::anyhow!("db lock"))
        .and_then(|db| db.list_libraries())
    {
        Ok(libs) => Json(libs).into_response(),
        Err(e) => api_err(e),
    }
}

#[derive(Deserialize)]
struct LibraryItemsQuery {
    #[serde(default)]
    unwatched: bool,
    #[serde(default = "default_sort")]
    sort: String,
    q: Option<String>,
}

fn default_sort() -> String {
    "title".into()
}

async fn get_library_items(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<LibraryItemsQuery>,
) -> Response {
    match state
        .db
        .lock()
        .map_err(|_| anyhow::anyhow!("db lock"))
        .and_then(|db| db.library_items(&id, q.unwatched, &q.sort, q.q.as_deref()))
    {
        Ok(items) => Json(items).into_response(),
        Err(e) => api_err(e),
    }
}

#[derive(Deserialize)]
struct SearchQuery {
    q: String,
    #[serde(default = "default_limit")]
    limit: usize,
    #[serde(default)]
    seerr: bool,
}

fn default_limit() -> usize {
    40
}

async fn search_items(
    State(state): State<Arc<AppState>>,
    Query(q): Query<SearchQuery>,
) -> Response {
    let local = match state
        .db
        .lock()
        .map_err(|_| anyhow::anyhow!("db lock"))
        .and_then(|db| db.search(&q.q, q.limit))
    {
        Ok(v) => v,
        Err(e) => return api_err(e),
    };
    let seerr = if q.seerr && !q.q.trim().is_empty() {
        let eco = state.config.read().await.ecosystem.clone();
        ecosystem::seerr_search(&eco, &q.q)
            .await
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    Json(json!({ "local": local, "seerr": seerr })).into_response()
}

async fn get_item_detail(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    match state
        .db
        .lock()
        .map_err(|_| anyhow::anyhow!("db lock"))
        .and_then(|db| db.item_detail(&id))
    {
        Ok(Some(detail)) => Json(detail).into_response(),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => api_err(e),
    }
}

async fn post_prewarm(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    let st = state.clone();
    tokio::spawn(async move {
        let _ = crate::proxy::prewarm_item(st, id).await;
    });
    Json(json!({ "ok": true })).into_response()
}

#[derive(Deserialize)]
struct BoolReq {
    value: bool,
}

async fn post_played(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<BoolReq>,
) -> Response {
    if let Ok(db) = state.db.lock() {
        let _ = db.update_local_progress(&id, 0.0, Some(req.value));
    }
    if let Ok((jf, uid)) = state.client_and_user().await {
        if jf.set_played(&uid, &id, req.value).await.is_err()
            && let Ok(db) = state.db.lock()
        {
            let _ = db.queue_pending_progress(&id, 0.0, Some(req.value));
        }
    } else if let Ok(db) = state.db.lock() {
        let _ = db.queue_pending_progress(&id, 0.0, Some(req.value));
    }
    state.emit(
        "item.updated",
        json!({ "item_id": id, "played": req.value }),
    );
    Json(json!({ "ok": true })).into_response()
}

async fn post_favorite(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<BoolReq>,
) -> Response {
    if let Ok((jf, uid)) = state.client_and_user().await {
        let _ = jf.set_favorite(&uid, &id, req.value).await;
    }
    state.emit(
        "item.updated",
        json!({ "item_id": id, "favorite": req.value }),
    );
    Json(json!({ "ok": true })).into_response()
}

async fn get_item_segments(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    let item = match state
        .db
        .lock()
        .ok()
        .and_then(|db| db.get_item(&id).ok())
        .flatten()
    {
        Some(i) => i,
        None => return StatusCode::NOT_FOUND.into_response(),
    };
    let mut segments = item.segments.clone();
    if let Ok((jf, _)) = state.client_and_user().await {
        let jf_segs = jf.fetch_media_segments(&id).await;
        if !jf_segs.is_empty() {
            segments = jf_segs;
        }
    }
    let sb_on = state.config.read().await.playback.sponsorblock_enabled;
    if sb_on
        && item.is_youtube
        && let Some(yt_id) = ecosystem::extract_youtube_id(&item)
    {
        let sb = ecosystem::fetch_sponsorblock_segments(&yt_id).await;
        segments.extend(sb);
    }
    Json(segments).into_response()
}

#[derive(Deserialize)]
struct ArtworkQuery {
    #[serde(default = "default_art_w")]
    w: u32,
}

fn default_art_w() -> u32 {
    400
}

async fn get_artwork(
    State(state): State<Arc<AppState>>,
    Path((id, kind)): Path<(String, String)>,
    Query(q): Query<ArtworkQuery>,
) -> Response {
    match crate::sync::ensure_artwork(&state, &id, &kind, q.w.clamp(120, 1920)).await {
        Ok(path) => match tokio::fs::read(&path).await {
            Ok(bytes) => Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "image/jpeg")
                .header(header::CACHE_CONTROL, "public, max-age=604800")
                .body(axum::body::Body::from(bytes))
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()),
            Err(e) => api_err(e),
        },
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn get_person(State(state): State<Arc<AppState>>, Path(name): Path<String>) -> Response {
    match state
        .db
        .lock()
        .map_err(|_| anyhow::anyhow!("db lock"))
        .and_then(|db| db.items_by_person(&name))
    {
        Ok(items) => Json(PersonPayload { name, items }).into_response(),
        Err(e) => api_err(e),
    }
}

async fn get_studio(State(state): State<Arc<AppState>>, Path(name): Path<String>) -> Response {
    match state
        .db
        .lock()
        .map_err(|_| anyhow::anyhow!("db lock"))
        .and_then(|db| db.items_by_studio(&name))
    {
        Ok(items) => Json(PersonPayload { name, items }).into_response(),
        Err(e) => api_err(e),
    }
}

#[derive(Deserialize)]
struct RoomFilterReq {
    #[serde(default)]
    other_users: Vec<String>,
    max_runtime_mins: Option<f64>,
    #[serde(default)]
    exclude_anime: bool,
    #[serde(default = "yes_bool")]
    movies_only: bool,
}

fn yes_bool() -> bool {
    true
}

async fn post_room_filter(
    State(state): State<Arc<AppState>>,
    Json(req): Json<RoomFilterReq>,
) -> Response {
    let mut exclude_ids = Vec::new();
    if !req.other_users.is_empty()
        && let Ok((jf, _)) = state.client_and_user().await
        && let Ok(users) = jf.list_users().await
    {
        for uname in &req.other_users {
            if let Some(u) = users.iter().find(|u| u.name.eq_ignore_ascii_case(uname))
                && let Ok(played) = jf.fetch_user_played_ids(&u.id).await
            {
                exclude_ids.extend(played);
            }
        }
    }
    match state
        .db
        .lock()
        .map_err(|_| anyhow::anyhow!("db lock"))
        .and_then(|db| {
            db.room_night_filter(
                req.max_runtime_mins,
                req.exclude_anime,
                &exclude_ids,
                req.movies_only,
            )
        }) {
        Ok(items) => Json(items).into_response(),
        Err(e) => api_err(e),
    }
}

// ---- Track Brain ----

async fn get_track_decision(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    let item = match state
        .db
        .lock()
        .ok()
        .and_then(|db| db.get_item(&id).ok())
        .flatten()
    {
        Some(i) => i,
        None => return StatusCode::NOT_FOUND.into_response(),
    };
    let sig = decider::stream_signature(&item.streams);
    if let Ok(db) = state.db.lock()
        && let Ok(Some(cached)) = db.get_track_decision(&item.id, item.series_id.as_deref())
        && (cached.source == "user_override" || cached.stream_signature == sig)
    {
        return Json(cached).into_response();
    }
    let (key, model) = {
        let cfg = state.config.read().await;
        (cfg.resolve_decider_key(), cfg.decider.model.clone())
    };
    let decision = decider::decide_tracks(&item, key.as_deref(), model.as_deref()).await;
    if let Ok(db) = state.db.lock() {
        let _ = db.save_track_decision(&decision, item.series_id.is_some());
    }
    Json(decision).into_response()
}

#[derive(Deserialize)]
struct TrackOverrideReq {
    audio_index: Option<i32>,
    subtitle_index: Option<i32>,
    secondary_subtitle_index: Option<i32>,
    #[serde(default = "yes_bool")]
    series_wide: bool,
}

async fn post_track_override(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<TrackOverrideReq>,
) -> Response {
    let item = match state
        .db
        .lock()
        .ok()
        .and_then(|db| db.get_item(&id).ok())
        .flatten()
    {
        Some(i) => i,
        None => return StatusCode::NOT_FOUND.into_response(),
    };
    let sig = decider::stream_signature(&item.streams);
    let d = TrackDecision {
        item_id: item.id.clone(),
        series_id: item.series_id.clone(),
        audio_index: req.audio_index,
        subtitle_index: req.subtitle_index,
        secondary_subtitle_index: req.secondary_subtitle_index,
        reason: "manual selection (remembered)".into(),
        source: "user_override".into(),
        confidence: 1.0,
        stream_signature: sig,
    };
    if let Ok(db) = state.db.lock()
        && let Err(e) = db.save_track_decision(&d, req.series_wide)
    {
        return api_err(e);
    }
    Json(d).into_response()
}

#[derive(Deserialize)]
struct FloatVal {
    value: f64,
}

async fn get_sub_delay(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Json<Value> {
    let v = state
        .db
        .lock()
        .map(|db| db.get_sub_delay(&id))
        .unwrap_or(0.0);
    Json(json!({ "item_id": id, "delay_secs": v }))
}

async fn post_sub_delay(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<FloatVal>,
) -> Response {
    match state
        .db
        .lock()
        .map_err(|_| anyhow::anyhow!("db lock"))
        .and_then(|db| db.set_sub_delay(&id, req.value))
    {
        Ok(()) => Json(json!({ "ok": true, "delay_secs": req.value })).into_response(),
        Err(e) => api_err(e),
    }
}

async fn get_library_speed(
    State(state): State<Arc<AppState>>,
    Path(key): Path<String>,
) -> Json<Value> {
    let v = state
        .db
        .lock()
        .map(|db| db.get_library_speed(&key))
        .unwrap_or(1.0);
    Json(json!({ "library_key": key, "speed": v }))
}

async fn post_library_speed(
    State(state): State<Arc<AppState>>,
    Path(key): Path<String>,
    Json(req): Json<FloatVal>,
) -> Response {
    match state
        .db
        .lock()
        .map_err(|_| anyhow::anyhow!("db lock"))
        .and_then(|db| db.set_library_speed(&key, req.value))
    {
        Ok(()) => Json(json!({ "ok": true, "speed": req.value })).into_response(),
        Err(e) => api_err(e),
    }
}

// ---- Playback Bridge ----

async fn get_playback(State(state): State<Arc<AppState>>) -> Json<PlaybackSnapshot> {
    Json(state.playback.read().await.clone())
}

async fn post_playback_state(
    State(state): State<Arc<AppState>>,
    Json(snap): Json<PlaybackSnapshot>,
) -> Json<Value> {
    *state.playback.write().await = snap.clone();
    state.emit(
        "playback.state",
        serde_json::to_value(&snap).unwrap_or_default(),
    );
    Json(json!({ "ok": true }))
}

async fn post_playback_command(
    State(state): State<Arc<AppState>>,
    Json(cmd): Json<Value>,
) -> Json<Value> {
    state.emit("playback.command", cmd.clone());
    Json(json!({ "ok": true, "dispatched": cmd }))
}

#[derive(Deserialize)]
struct ProgressReportReq {
    item_id: String,
    position_secs: f64,
    duration_secs: f64,
    paused: bool,
    stopped: bool,
    audio_index: Option<i32>,
    subtitle_index: Option<i32>,
}

async fn post_playback_progress(
    State(state): State<Arc<AppState>>,
    Json(req): Json<ProgressReportReq>,
) -> Json<Value> {
    let completed = req.duration_secs > 30.0 && (req.position_secs / req.duration_secs) >= 0.92;
    let played_opt = if completed { Some(true) } else { None };
    if let Ok(db) = state.db.lock() {
        let _ = db.update_local_progress(&req.item_id, req.position_secs, played_opt);
    }
    if let Ok((jf, uid)) = state.client_and_user().await {
        let res = if req.stopped {
            jf.report_playing_stopped(&req.item_id, req.position_secs)
                .await
        } else {
            jf.report_playing_progress(
                &req.item_id,
                req.position_secs,
                req.paused,
                req.audio_index,
                req.subtitle_index,
            )
            .await
        };
        if completed {
            let _ = jf.set_played(&uid, &req.item_id, true).await;
            state.emit("episode.completed", json!({ "item_id": req.item_id }));
        }
        if res.is_err()
            && let Ok(db) = state.db.lock()
        {
            let _ = db.queue_pending_progress(&req.item_id, req.position_secs, played_opt);
        }
    } else if let Ok(db) = state.db.lock() {
        let _ = db.queue_pending_progress(&req.item_id, req.position_secs, played_opt);
    }
    Json(json!({ "ok": true, "completed": completed }))
}

async fn get_audio_devices(State(state): State<Arc<AppState>>) -> Json<Vec<AudioDeviceInfo>> {
    Json(state.audio_devices.read().await.clone())
}

async fn post_audio_devices(
    State(state): State<Arc<AppState>>,
    Json(devs): Json<Vec<AudioDeviceInfo>>,
) -> Json<Value> {
    *state.audio_devices.write().await = devs;
    Json(json!({ "ok": true }))
}

// ---- Queue ----

async fn get_queue(State(state): State<Arc<AppState>>) -> Response {
    match state
        .db
        .lock()
        .map_err(|_| anyhow::anyhow!("db lock"))
        .and_then(|db| db.list_queue())
    {
        Ok(q) => Json(q).into_response(),
        Err(e) => api_err(e),
    }
}

#[derive(Deserialize)]
struct QueueAddReq {
    item_id: String,
}

async fn post_queue_add(
    State(state): State<Arc<AppState>>,
    Json(req): Json<QueueAddReq>,
) -> Response {
    match state
        .db
        .lock()
        .map_err(|_| anyhow::anyhow!("db lock"))
        .and_then(|db| db.enqueue(&req.item_id))
    {
        Ok(entry) => {
            state.emit(
                "queue.updated",
                json!({ "action": "add", "item_id": req.item_id }),
            );
            Json(entry).into_response()
        }
        Err(e) => api_err(e),
    }
}

async fn delete_queue_entry(State(state): State<Arc<AppState>>, Path(id): Path<i64>) -> Response {
    match state
        .db
        .lock()
        .map_err(|_| anyhow::anyhow!("db lock"))
        .and_then(|db| db.remove_queue_entry(id))
    {
        Ok(()) => {
            state.emit("queue.updated", json!({ "action": "remove", "id": id }));
            Json(json!({ "ok": true })).into_response()
        }
        Err(e) => api_err(e),
    }
}

async fn post_queue_clear(State(state): State<Arc<AppState>>) -> Response {
    match state
        .db
        .lock()
        .map_err(|_| anyhow::anyhow!("db lock"))
        .and_then(|db| db.clear_queue())
    {
        Ok(()) => {
            state.emit("queue.updated", json!({ "action": "clear" }));
            Json(json!({ "ok": true })).into_response()
        }
        Err(e) => api_err(e),
    }
}

async fn post_queue_next(State(state): State<Arc<AppState>>) -> Response {
    match state
        .db
        .lock()
        .map_err(|_| anyhow::anyhow!("db lock"))
        .and_then(|db| db.pop_queue())
    {
        Ok(Some(entry)) => {
            state.emit(
                "queue.updated",
                json!({ "action": "pop", "item_id": entry.item_id }),
            );
            state.emit(
                "playback.command",
                json!({ "cmd": "play", "item_id": entry.item_id }),
            );
            Json(entry).into_response()
        }
        Ok(None) => Json(json!({ "empty": true })).into_response(),
        Err(e) => api_err(e),
    }
}

// ---- Downloads ----

async fn get_downloads(State(state): State<Arc<AppState>>) -> Response {
    match state
        .db
        .lock()
        .map_err(|_| anyhow::anyhow!("db lock"))
        .and_then(|db| db.list_downloads())
    {
        Ok(list) => Json(list).into_response(),
        Err(e) => api_err(e),
    }
}

async fn post_download_add(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    match crate::proxy::spawn_download(state, id) {
        Ok(job) => Json(job).into_response(),
        Err(e) => api_err(e),
    }
}

async fn delete_download(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    let path = match state
        .db
        .lock()
        .map_err(|_| anyhow::anyhow!("db lock"))
        .and_then(|db| db.delete_download(&id))
    {
        Ok(p) => p,
        Err(e) => return api_err(e),
    };
    if let Some(p) = path {
        let _ = tokio::fs::remove_file(p).await;
    }
    state.emit("download.removed", json!({ "item_id": id }));
    Json(json!({ "ok": true })).into_response()
}

// ---- Clips & Ecosystem ----

async fn post_clip_export(
    State(state): State<Arc<AppState>>,
    Json(req): Json<ClipExportRequest>,
) -> Response {
    let (local_offline, container) = match state.db.lock() {
        Ok(db) => {
            let off = db
                .get_download(&req.item_id)
                .ok()
                .flatten()
                .filter(|d| d.status == "completed")
                .and_then(|d| d.local_path);
            let cont = db
                .get_item(&req.item_id)
                .ok()
                .flatten()
                .and_then(|i| i.container);
            (off, cont)
        }
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };

    let input = if let Some(p) = local_offline {
        p
    } else {
        match state.client_and_user().await {
            Ok((jf, _)) => jf.direct_stream_url(&req.item_id, container.as_deref()),
            Err(e) => return api_err(e),
        }
    };

    let ts = chrono::Utc::now().format("%Y%m%d-%H%M%S");
    let out_path = state.clips_dir.join(format!(
        "clip-{}-{ts}.mp4",
        &req.item_id[..req.item_id.len().min(8)]
    ));
    let zcmd = state.config.read().await.ecosystem.zipline_cmd.clone();

    let res = tokio::task::spawn_blocking(move || {
        ecosystem::export_clip(
            &input,
            &out_path,
            req.start_secs,
            req.end_secs,
            req.burn_subs,
            req.upload_zipline,
            zcmd.as_deref(),
        )
    })
    .await;

    match res {
        Ok(Ok(result)) => Json(result).into_response(),
        Ok(Err(e)) => api_err(e),
        Err(e) => api_err(e),
    }
}

#[derive(Deserialize)]
struct SeerrSearchQ {
    q: String,
}

async fn get_seerr_search(
    State(state): State<Arc<AppState>>,
    Query(q): Query<SeerrSearchQ>,
) -> Response {
    let eco = state.config.read().await.ecosystem.clone();
    match ecosystem::seerr_search(&eco, &q.q).await {
        Ok(r) => Json(r).into_response(),
        Err(e) => api_err(e),
    }
}

#[derive(Deserialize)]
struct SeerrReqBody {
    media_type: String,
    tmdb_id: i64,
}

async fn post_seerr_request(
    State(state): State<Arc<AppState>>,
    Json(req): Json<SeerrReqBody>,
) -> Response {
    let eco = state.config.read().await.ecosystem.clone();
    match ecosystem::seerr_request(&eco, &req.media_type, req.tmdb_id).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => api_err(e),
    }
}

#[derive(Deserialize)]
struct MalSyncBody {
    #[serde(default)]
    apply: bool,
}

async fn post_mal_sync(
    State(state): State<Arc<AppState>>,
    Json(req): Json<MalSyncBody>,
) -> Response {
    let eco = state.config.read().await.ecosystem.clone();
    let res =
        tokio::task::spawn_blocking(move || ecosystem::run_mal_sync(&eco, req.apply, true)).await;
    match res {
        Ok(Ok(out)) => Json(json!({ "ok": true, "output": out })).into_response(),
        Ok(Err(e)) => api_err(e),
        Err(e) => api_err(e),
    }
}

// ---- Sessions (Cast) & SyncPlay ----

async fn get_sessions(State(state): State<Arc<AppState>>) -> Response {
    let Ok((jf, _)) = state.client_and_user().await else {
        return api_err("Jellyfin unavailable");
    };
    match jf.list_sessions().await {
        Ok(s) => Json(s).into_response(),
        Err(e) => api_err(e),
    }
}

#[derive(Deserialize)]
struct CastPlayReq {
    item_ids: Vec<String>,
    start_secs: Option<f64>,
}

async fn post_cast_play(
    State(state): State<Arc<AppState>>,
    Path(session_id): Path<String>,
    Json(req): Json<CastPlayReq>,
) -> Response {
    let Ok((jf, _)) = state.client_and_user().await else {
        return api_err("Jellyfin unavailable");
    };
    match jf
        .cast_play_items(&session_id, &req.item_ids, req.start_secs)
        .await
    {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => api_err(e),
    }
}

#[derive(Deserialize)]
struct CastStateReq {
    command: String,
    seek_secs: Option<f64>,
}

async fn post_cast_playstate(
    State(state): State<Arc<AppState>>,
    Path(session_id): Path<String>,
    Json(req): Json<CastStateReq>,
) -> Response {
    let Ok((jf, _)) = state.client_and_user().await else {
        return api_err("Jellyfin unavailable");
    };
    match jf
        .cast_playstate(&session_id, &req.command, req.seek_secs)
        .await
    {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => api_err(e),
    }
}

#[derive(Deserialize)]
struct CastMsgReq {
    header: String,
    text: String,
}

async fn post_cast_message(
    State(state): State<Arc<AppState>>,
    Path(session_id): Path<String>,
    Json(req): Json<CastMsgReq>,
) -> Response {
    let Ok((jf, _)) = state.client_and_user().await else {
        return api_err("Jellyfin unavailable");
    };
    match jf.cast_message(&session_id, &req.header, &req.text).await {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => api_err(e),
    }
}

async fn get_syncplay(State(state): State<Arc<AppState>>) -> Response {
    let Ok((jf, _)) = state.client_and_user().await else {
        return api_err("Jellyfin unavailable");
    };
    match jf.syncplay_list().await {
        Ok(list) => Json(list).into_response(),
        Err(e) => api_err(e),
    }
}

#[derive(Deserialize)]
struct NameBody {
    name: String,
}

async fn post_syncplay_new(
    State(state): State<Arc<AppState>>,
    Json(req): Json<NameBody>,
) -> Response {
    let Ok((jf, _)) = state.client_and_user().await else {
        return api_err("Jellyfin unavailable");
    };
    match jf.syncplay_create(&req.name).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => api_err(e),
    }
}

#[derive(Deserialize)]
struct GroupIdBody {
    group_id: String,
}

async fn post_syncplay_join(
    State(state): State<Arc<AppState>>,
    Json(req): Json<GroupIdBody>,
) -> Response {
    let Ok((jf, _)) = state.client_and_user().await else {
        return api_err("Jellyfin unavailable");
    };
    match jf.syncplay_join(&req.group_id).await {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => api_err(e),
    }
}

async fn post_syncplay_leave(State(state): State<Arc<AppState>>) -> Response {
    let Ok((jf, _)) = state.client_and_user().await else {
        return api_err("Jellyfin unavailable");
    };
    match jf.syncplay_leave().await {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => api_err(e),
    }
}

async fn post_syncplay_play(State(state): State<Arc<AppState>>) -> Response {
    let Ok((jf, _)) = state.client_and_user().await else {
        return api_err("Jellyfin unavailable");
    };
    match jf.syncplay_play().await {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => api_err(e),
    }
}

async fn post_syncplay_pause(State(state): State<Arc<AppState>>) -> Response {
    let Ok((jf, _)) = state.client_and_user().await else {
        return api_err("Jellyfin unavailable");
    };
    match jf.syncplay_pause().await {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => api_err(e),
    }
}

async fn post_syncplay_seek(
    State(state): State<Arc<AppState>>,
    Json(req): Json<FloatVal>,
) -> Response {
    let Ok((jf, _)) = state.client_and_user().await else {
        return api_err("Jellyfin unavailable");
    };
    match jf.syncplay_seek(req.value).await {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => api_err(e),
    }
}

// ---- Full Admin Workspace API ----

async fn get_admin_overview(State(state): State<Arc<AppState>>) -> Response {
    let Ok((jf, _)) = state.client_and_user().await else {
        return api_err("Jellyfin unavailable");
    };
    let (server, sessions, libraries, users, tasks, plugins, api_keys, logs) = tokio::join!(
        jf.server_info(),
        jf.list_sessions(),
        jf.admin_virtual_folders(),
        jf.list_users(),
        jf.admin_scheduled_tasks(),
        jf.admin_list_plugins(),
        jf.admin_list_api_keys(),
        jf.admin_list_logs(),
    );
    let sessions = sessions.unwrap_or_default();
    let transcoding_count = sessions.iter().filter(|s| s.is_transcoding).count();
    let overview = AdminOverview {
        server: server.unwrap_or_default(),
        sessions,
        transcoding_count,
        libraries: libraries.unwrap_or_default(),
        users: users.unwrap_or_default(),
        tasks: tasks.unwrap_or_default(),
        plugins: plugins.unwrap_or_default(),
        api_keys: api_keys.unwrap_or_default(),
        logs: logs.unwrap_or_default(),
    };
    Json(overview).into_response()
}

async fn post_admin_scan(State(state): State<Arc<AppState>>) -> Response {
    let Ok((jf, _)) = state.client_and_user().await else {
        return api_err("Jellyfin unavailable");
    };
    match jf.admin_refresh_libraries().await {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => api_err(e),
    }
}

async fn get_admin_tasks(State(state): State<Arc<AppState>>) -> Response {
    let Ok((jf, _)) = state.client_and_user().await else {
        return api_err("Jellyfin unavailable");
    };
    match jf.admin_scheduled_tasks().await {
        Ok(t) => Json(t).into_response(),
        Err(e) => api_err(e),
    }
}

async fn post_admin_task_run(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    let Ok((jf, _)) = state.client_and_user().await else {
        return api_err("Jellyfin unavailable");
    };
    match jf.admin_run_task(&id).await {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => api_err(e),
    }
}

async fn post_admin_task_stop(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    let Ok((jf, _)) = state.client_and_user().await else {
        return api_err("Jellyfin unavailable");
    };
    match jf.admin_stop_task(&id).await {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => api_err(e),
    }
}

async fn get_admin_users(State(state): State<Arc<AppState>>) -> Response {
    let Ok((jf, _)) = state.client_and_user().await else {
        return api_err("Jellyfin unavailable");
    };
    match jf.list_users().await {
        Ok(u) => Json(u).into_response(),
        Err(e) => api_err(e),
    }
}

#[derive(Deserialize)]
struct CreateUserReq {
    name: String,
    password: String,
}

async fn post_admin_user_create(
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreateUserReq>,
) -> Response {
    if req.name.trim().is_empty() {
        return bad_req("username cannot be empty");
    }
    let Ok((jf, _)) = state.client_and_user().await else {
        return api_err("Jellyfin unavailable");
    };
    match jf.admin_create_user(req.name.trim(), &req.password).await {
        Ok(u) => Json(u).into_response(),
        Err(e) => api_err(e),
    }
}

async fn delete_admin_user(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    let Ok((jf, _)) = state.client_and_user().await else {
        return api_err("Jellyfin unavailable");
    };
    match jf.admin_delete_user(&id).await {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => api_err(e),
    }
}

#[derive(Deserialize)]
struct UserPolicyReq {
    is_admin: Option<bool>,
    is_disabled: Option<bool>,
    enable_video_transcoding: Option<bool>,
    enable_remote_access: Option<bool>,
}

async fn post_admin_user_policy(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<UserPolicyReq>,
) -> Response {
    let Ok((jf, _)) = state.client_and_user().await else {
        return api_err("Jellyfin unavailable");
    };
    match jf
        .admin_update_user_policy(
            &id,
            req.is_admin,
            req.is_disabled,
            req.enable_video_transcoding,
            req.enable_remote_access,
        )
        .await
    {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => api_err(e),
    }
}

async fn get_admin_api_keys(State(state): State<Arc<AppState>>) -> Response {
    let Ok((jf, _)) = state.client_and_user().await else {
        return api_err("Jellyfin unavailable");
    };
    match jf.admin_list_api_keys().await {
        Ok(k) => Json(k).into_response(),
        Err(e) => api_err(e),
    }
}

async fn post_admin_api_key_create(
    State(state): State<Arc<AppState>>,
    Json(req): Json<NameBody>,
) -> Response {
    if req.name.trim().is_empty() {
        return bad_req("app name cannot be empty");
    }
    let Ok((jf, _)) = state.client_and_user().await else {
        return api_err("Jellyfin unavailable");
    };
    match jf.admin_create_api_key(req.name.trim()).await {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => api_err(e),
    }
}

async fn delete_admin_api_key(
    State(state): State<Arc<AppState>>,
    Path(key): Path<String>,
) -> Response {
    let Ok((jf, _)) = state.client_and_user().await else {
        return api_err("Jellyfin unavailable");
    };
    match jf.admin_revoke_api_key(&key).await {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => api_err(e),
    }
}

async fn get_admin_plugins(State(state): State<Arc<AppState>>) -> Response {
    let Ok((jf, _)) = state.client_and_user().await else {
        return api_err("Jellyfin unavailable");
    };
    match jf.admin_list_plugins().await {
        Ok(p) => Json(p).into_response(),
        Err(e) => api_err(e),
    }
}

async fn get_admin_logs(State(state): State<Arc<AppState>>) -> Response {
    let Ok((jf, _)) = state.client_and_user().await else {
        return api_err("Jellyfin unavailable");
    };
    match jf.admin_list_logs().await {
        Ok(l) => Json(l).into_response(),
        Err(e) => api_err(e),
    }
}

#[derive(Deserialize)]
struct LogTailQuery {
    #[serde(default = "default_tail")]
    tail: usize,
}

fn default_tail() -> usize {
    200
}

async fn get_admin_log_read(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    Query(q): Query<LogTailQuery>,
) -> Response {
    let Ok((jf, _)) = state.client_and_user().await else {
        return api_err("Jellyfin unavailable");
    };
    match jf.admin_read_log(&name, q.tail).await {
        Ok(text) => Json(json!({ "name": name, "content": text })).into_response(),
        Err(e) => api_err(e),
    }
}

#[derive(Deserialize)]
struct IdentifySearchReq {
    item_type: String,
    name: String,
    year: Option<i32>,
}

async fn post_admin_identify_search(
    State(state): State<Arc<AppState>>,
    Json(req): Json<IdentifySearchReq>,
) -> Response {
    let Ok((jf, _)) = state.client_and_user().await else {
        return api_err("Jellyfin unavailable");
    };
    match jf
        .admin_remote_search(&req.item_type, &req.name, req.year)
        .await
    {
        Ok(r) => Json(r).into_response(),
        Err(e) => api_err(e),
    }
}

#[derive(Deserialize)]
struct IdentifyApplyReq {
    result: RemoteSearchResult,
    #[serde(default = "yes_bool")]
    replace_images: bool,
}

async fn post_admin_identify_apply(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<IdentifyApplyReq>,
) -> Response {
    let Ok((jf, _)) = state.client_and_user().await else {
        return api_err("Jellyfin unavailable");
    };
    match jf
        .admin_apply_remote_search(&id, &req.result, req.replace_images)
        .await
    {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => api_err(e),
    }
}

async fn post_admin_item_refresh(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    let Ok((jf, _)) = state.client_and_user().await else {
        return api_err("Jellyfin unavailable");
    };
    match jf.admin_refresh_item(&id, true).await {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => api_err(e),
    }
}
