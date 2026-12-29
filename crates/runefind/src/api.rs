use std::convert::Infallible;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use futures_util::Stream;
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};
use tokio_stream::StreamExt;
use tokio_stream::wrappers::BroadcastStream;

use runefin_core::config::Config;
use runefin_core::decider;
use runefin_core::ecosystem::{self, BazarrTarget, ClipSubtitle, ClipTracks};
use runefin_core::models::{
    AdminOverview, ApiKeyInfo, AudioDeviceInfo, ClipExportRequest, MediaItem, MediaSegment,
    MediaStream, PersonPayload, PlaybackSnapshot, RemoteSearchResult, RemoteSession, TrackDecision,
};
use runefin_core::sessions::{self, TargetError};
use runefin_core::{JellyfinClient, sanitize_url_secrets};

use crate::AppState;
use crate::db::Db;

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
        .route("/items/{id}/preview", get(crate::trickplay::preview))
        .route("/items/{id}/artwork/{kind}", get(get_artwork))
        // `{id}` never matches an empty segment.
        .route("/items//artwork/{kind}", get(missing_id))
        .route("/items//preview", get(missing_id))
        .route("/people/{name}", get(get_person))
        .route("/studios/{name}", get(get_studio))
        .route("/room-filter", post(post_room_filter))
        // Track Brain & Preferences
        .route("/tracks/{id}/decide", get(get_track_decision))
        .route(
            "/tracks/{id}/override",
            post(post_track_override).put(post_track_override),
        )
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
        .route(
            "/downloads/season/{series_id}/{season_number}",
            post(post_download_season),
        )
        .route("/proxy/stream/{id}", get(crate::proxy::stream_handler))
        .route("/proxy/stream/", get(missing_id))
        .route(
            "/proxy/subtitle/{item_id}/{index}",
            get(crate::subtitle::handler),
        )
        // Clips & Ecosystem
        .route("/clips/export", post(post_clip_export))
        .route("/seerr/status", get(crate::seerr_api::get_status))
        .route("/seerr/discover", get(crate::seerr_api::get_discover))
        .route("/seerr/search", get(crate::seerr_api::get_search))
        .route(
            "/seerr/detail/{media_type}/{tmdb_id}",
            get(crate::seerr_api::get_detail),
        )
        .route("/seerr/requests", get(crate::seerr_api::get_requests))
        .route(
            "/seerr/profiles/{media_type}",
            get(crate::seerr_api::get_profiles),
        )
        .route("/seerr/request", post(crate::seerr_api::post_request))
        .route(
            "/seerr/request/{id}",
            delete(crate::seerr_api::delete_request),
        )
        .route("/seerr/image", get(crate::seerr_art::image))
        .route("/seerr/image/", get(crate::seerr_art::image))
        .route("/seerr/image/{*rest}", get(crate::seerr_art::image))
        .route("/bazarr/search/{item_id}", post(post_bazarr_search))
        .route("/mal/sync", post(post_mal_sync))
        // Remote Sessions (Cast) & SyncPlay
        .route("/sessions", get(get_sessions))
        .route("/cast/{session_id}/play", post(post_cast_play))
        .route("/cast/{session_id}/playstate", post(post_cast_playstate))
        .route("/cast/{session_id}/stop", post(post_cast_stop))
        .route("/cast/{session_id}/volume", post(post_cast_volume))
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
        .route("/admin/users/{id}/password", post(post_admin_user_password))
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
        .layer(middleware::from_fn(local_only))
        .with_state(state)
}

/// Parses a daemon address, refusing anything other machines could reach.
pub fn loopback_addr(addr: &str) -> anyhow::Result<SocketAddr> {
    let bare = addr.trim().trim_end_matches('/');
    let bare = bare.strip_prefix("http://").unwrap_or(bare);
    let parsed = match bare.strip_prefix("localhost:") {
        Some(port) => port
            .parse()
            .ok()
            .map(|port| SocketAddr::from((Ipv4Addr::LOCALHOST, port))),
        None => bare.parse().ok(),
    };
    parsed
        .filter(|a| a.ip().is_loopback())
        .ok_or_else(|| anyhow::anyhow!("daemon_addr must be a loopback ip:port, got '{addr}'"))
}

/// Web pages can reach loopback ports. No runefind client is a web page, so refuse requests a
/// page could have made, including through DNS rebinding.
async fn local_only(req: Request, next: Next) -> Response {
    if from_web_page(req.headers()) {
        return error(StatusCode::FORBIDDEN, "browser requests are not allowed");
    }
    next.run(req).await
}

fn from_web_page(headers: &HeaderMap) -> bool {
    let foreign_host = headers.get(header::HOST).is_some_and(|host| {
        let host = host.to_str().unwrap_or("invalid");
        let name = match host.rsplit_once(':') {
            Some((name, port)) if port.bytes().all(|b| b.is_ascii_digit()) => name,
            _ => host,
        };
        let name = name.trim_start_matches('[').trim_end_matches(']');
        !name.eq_ignore_ascii_case("localhost")
            && !name.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
    });
    // `none` is a person opening the URL directly.
    let fetched = headers
        .get("sec-fetch-site")
        .is_some_and(|site| site != "none");
    foreign_host || fetched || headers.contains_key(header::ORIGIN)
}

fn error(status: StatusCode, msg: impl std::fmt::Display) -> Response {
    let msg = sanitize_url_secrets(&msg.to_string());
    (status, Json(json!({ "error": msg }))).into_response()
}

fn api_err(err: impl std::fmt::Display) -> Response {
    error(StatusCode::BAD_GATEWAY, err)
}

fn bad_req(msg: impl std::fmt::Display) -> Response {
    error(StatusCode::BAD_REQUEST, msg)
}

async fn missing_id() -> Response {
    bad_req("invalid item id")
}

/// Jellyfin stores compact lowercase ids. Only a cold catalog needs an upstream lookup.
pub(crate) fn media_item(
    state: &AppState,
    id: &str,
) -> Result<(String, Option<MediaItem>), Response> {
    let uuid = uuid::Uuid::try_parse(id)
        .ok()
        .filter(|_| matches!(id.len(), 32 | 36))
        .ok_or_else(|| bad_req("invalid item id"))?;
    let normalized = uuid.simple().to_string();
    let db = state
        .db
        .lock()
        .map_err(|_| error(StatusCode::INTERNAL_SERVER_ERROR, "db lock"))?;
    let item = db.get_item(&normalized).map_err(api_err)?;
    if item.is_none()
        && normalized != id
        && let Some(exact) = db.get_item(id).map_err(api_err)?
    {
        return Ok((id.to_owned(), Some(exact)));
    }
    if item.is_none() && db.has_items().map_err(api_err)? {
        return Err(error(StatusCode::NOT_FOUND, "item not found"));
    }
    Ok((normalized, item))
}

/// Looks up a catalog item, or returns the response to send instead.
fn find_item(state: &AppState, id: &str) -> Result<MediaItem, Response> {
    let found = state
        .db
        .lock()
        .map_err(|_| anyhow::anyhow!("db lock"))
        .and_then(|db| db.get_item(id));
    match found {
        Ok(Some(item)) => Ok(item),
        Ok(None) => Err(error(
            StatusCode::NOT_FOUND,
            "item not in the local catalog",
        )),
        Err(e) => Err(error(StatusCode::INTERNAL_SERVER_ERROR, e)),
    }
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
    // One load, so the two fields always agree. A gauge orders nothing else.
    let ui_subscribers = state.ui_clients.load(Ordering::Relaxed);
    Json(json!({
        "ok": true,
        "service": "runefind",
        "version": env!("CARGO_PKG_VERSION"),
        "jellyfin_configured": connected,
        "last_sync_epoch_ms": last_sync,
        "ui_connected": ui_subscribers > 0,
        "ui_subscribers": ui_subscribers,
    }))
}

#[derive(Deserialize)]
struct EventsQuery {
    client: Option<String>,
}

/// Counts one connected desktop app for as long as its event stream lives.
struct UiClient(Arc<AppState>);

impl UiClient {
    fn new(state: Arc<AppState>) -> Self {
        state.ui_clients.fetch_add(1, Ordering::SeqCst);
        Self(state)
    }
}

impl Drop for UiClient {
    fn drop(&mut self) {
        self.0.ui_clients.fetch_sub(1, Ordering::SeqCst);
    }
}

async fn events_sse(
    State(state): State<Arc<AppState>>,
    Query(q): Query<EventsQuery>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    // Subscribe before counting, so a counted app never misses a command.
    let rx = state.events.subscribe();
    let ui = (q.client.as_deref() == Some("ui")).then(|| UiClient::new(state));
    let stream = BroadcastStream::new(rx).filter_map(move |msg| {
        let _connected = &ui;
        let ev = msg.ok()?;
        let data = serde_json::to_string(&ev).unwrap_or_default();
        Some(Ok(Event::default().event(ev.kind).data(data)))
    });
    Sse::new(stream).keep_alive(KeepAlive::default())
}

async fn trigger_sync(State(state): State<Arc<AppState>>) -> Response {
    match crate::sync::sync_all(state).await {
        Ok(n) => Json(json!({ "ok": true, "synced_items": n })).into_response(),
        Err(e) => api_err(e),
    }
}

const HIDDEN: &str = "••••";

fn config_secrets(cfg: &mut Config) -> [&mut Option<String>; 4] {
    [
        &mut cfg.jellyfin_api_key,
        &mut cfg.decider.key,
        &mut cfg.ecosystem.seerr_api_key,
        &mut cfg.ecosystem.bazarr_api_key,
    ]
}

/// Names a service whose stored, environment or `opa` key this change would send to another
/// server. A new address needs its key supplied with it. Clearing a key is refused as well: it
/// would fall back to one that was never meant for the current address.
fn redirected_secret(current: &Config, incoming: &Config) -> Option<&'static str> {
    let services = |cfg: &Config| {
        let eco = &cfg.ecosystem;
        [
            (Some(cfg.jellyfin_url.clone()), cfg.jellyfin_api_key.clone()),
            (eco.seerr_url.clone(), eco.seerr_api_key.clone()),
            (eco.bazarr_url.clone(), eco.bazarr_api_key.clone()),
        ]
    };
    let origin = |url: &str| reqwest::Url::parse(url.trim()).map(|u| u.origin()).ok();
    let set = |key: &Option<String>| key.as_deref().is_some_and(|k| !k.trim().is_empty());
    ["Jellyfin", "Seerr", "Bazarr"]
        .into_iter()
        .zip(services(current).into_iter().zip(services(incoming)))
        .find_map(|(name, ((old_url, old_key), (new_url, new_key)))| {
            let new_url = new_url.filter(|u| !u.trim().is_empty())?;
            let moved = old_url.as_deref() != Some(new_url.as_str())
                && old_url.as_deref().and_then(origin) != origin(&new_url);
            let supplied = set(&new_key) && !new_key.as_deref()?.trim().starts_with('•');
            let cleared = set(&old_key) && !set(&new_key);
            ((moved && !supplied) || cleared).then_some(name)
        })
}

async fn get_config(State(state): State<Arc<AppState>>) -> Json<Config> {
    let mut cfg = state.config.read().await.clone();
    for secret in config_secrets(&mut cfg).into_iter().flatten() {
        *secret = HIDDEN.into();
    }
    Json(cfg)
}

async fn update_config(
    State(state): State<Arc<AppState>>,
    Json(mut incoming): Json<Config>,
) -> Response {
    if let Err(e) = loopback_addr(&incoming.daemon_addr) {
        return bad_req(e);
    }
    let mut current = state.config.write().await;
    if let Some(name) = redirected_secret(&current, &incoming) {
        return bad_req(format!(
            "changing the {name} server or clearing its key needs a new {name} API key in the same request"
        ));
    }
    // A masked value means "unchanged".
    let mut known = current.clone();
    for (new, old) in config_secrets(&mut incoming)
        .into_iter()
        .zip(config_secrets(&mut known))
    {
        if new.as_deref().is_some_and(|v| v.starts_with('•')) {
            *new = old.take();
        }
    }
    if let Err(e) = incoming.save() {
        return error(StatusCode::INTERNAL_SERVER_ERROR, e);
    }
    let private = std::os::unix::fs::PermissionsExt::from_mode(0o600);
    if let Err(e) = std::fs::set_permissions(Config::path(), private) {
        tracing::warn!(error = %e, "could not make config.json private");
    }
    if identity_changed(&current, &incoming) {
        state.reset_identity().await;
    }
    *current = incoming;
    drop(current);
    state.emit("config.updated", json!({}));
    Json(json!({ "ok": true })).into_response()
}

/// Changes that retire the cached Jellyfin client/user and every Seerr credential or cache.
fn identity_changed(current: &Config, incoming: &Config) -> bool {
    current.jellyfin_url != incoming.jellyfin_url
        || current.jellyfin_user != incoming.jellyfin_user
        || current.jellyfin_api_key != incoming.jellyfin_api_key
        || current.ecosystem.seerr_url != incoming.ecosystem.seerr_url
        || current.ecosystem.seerr_api_key != incoming.ecosystem.seerr_api_key
}

// ---- Catalog ----

async fn get_home(State(state): State<Arc<AppState>>) -> Response {
    let offline = state.jellyfin.read().await.is_none();
    // Never resolve Seerr credentials or warm requests on an offline/isolated daemon.
    let requests = if offline {
        Vec::new()
    } else {
        state.seerr.home_requests(&state)
    };
    match state
        .db
        .lock()
        .map_err(|_| anyhow::anyhow!("db lock"))
        .and_then(|db| {
            let mut payload = db.home_payload(offline)?;
            payload.from_requests = db.request_shelf(&requests)?;
            Ok(payload)
        }) {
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
    #[serde(default)]
    favorites: bool,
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
        .and_then(|db| db.library_items(&id, q.unwatched, q.favorites, &q.sort, q.q.as_deref()))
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
    if q.seerr && !q.q.trim().is_empty() {
        return match crate::seerr_api::search_remote(&state, &q.q, 1).await {
            Ok(seerr) => Json(json!({ "local": local, "seerr": seerr })).into_response(),
            Err(error) => {
                Json(json!({ "local": local, "seerr": [], "seerr_error": error.message() }))
                    .into_response()
            }
        };
    }
    Json(json!({ "local": local, "seerr": [] })).into_response()
}

async fn get_item_detail(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    let detail = state
        .db
        .lock()
        .map_err(|_| anyhow::anyhow!("db lock"))
        .and_then(|db| {
            let mut detail = db.item_detail(&id)?;
            if let Some(d) = &mut detail {
                let target = match &d.next_episode {
                    Some(next) if d.item.item_type == "Series" => next,
                    _ => &d.item,
                };
                d.track_decision =
                    stored_override(&db, target).or_else(|| stored_inference(&db, target));
            }
            Ok(detail)
        });
    let mut detail = match detail {
        Ok(Some(detail)) => detail,
        Ok(None) => return StatusCode::NOT_FOUND.into_response(),
        Err(e) => return api_err(e),
    };
    detail.item.segments = merged_segments(&state, &detail.item).await;
    Json(detail).into_response()
}

/// Server segments always win, but chapter inference fills kinds the server does not provide.
async fn merged_segments(state: &AppState, item: &MediaItem) -> Vec<MediaSegment> {
    let mut base = match state.jellyfin.read().await.clone() {
        Some(jf) => jf.fetch_media_segments(&item.id).await,
        None => Vec::new(),
    };
    // Offline server segments and any SponsorBlock segments on the item survive a merge.
    let live_server = !base.is_empty();
    for seg in &item.segments {
        let keep = seg.source == "sponsorblock" || (!live_server && seg.source == "jellyfin");
        if keep && !base.iter().any(|known| known.id == seg.id) {
            base.push(seg.clone());
        }
    }
    let inferred = runefin_core::segments::infer_segments(item);
    runefin_core::segments::merge_segments(base, inferred)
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
        state.invalidate_defaults(&id);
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FavoriteReq {
    value: bool,
}

async fn post_favorite(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    req: Result<Json<FavoriteReq>, JsonRejection>,
) -> Response {
    let Ok(Json(req)) = req else {
        return bad_req("body must be {\"value\": true|false}");
    };
    if id.is_empty() {
        return bad_req("invalid item id");
    }
    let updated = state
        .db
        .lock()
        .map_err(|_| anyhow::anyhow!("db lock"))
        .and_then(|db| db.set_favorite(&id, req.value));
    match updated {
        Ok(true) => {}
        Ok(false) => return error(StatusCode::NOT_FOUND, "item not found"),
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
    if state.jellyfin.read().await.is_some()
        && let Ok((jf, uid)) = state.client_and_user().await
    {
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
    let mut segments = merged_segments(&state, &item).await;
    let sb_on = state.config.read().await.playback.sponsorblock_enabled;
    if sb_on
        && item.is_youtube
        && let Some(yt_id) = ecosystem::extract_youtube_id(&item)
    {
        for seg in ecosystem::fetch_sponsorblock_segments(&yt_id).await {
            if !segments.iter().any(|known| known.id == seg.id) {
                segments.push(seg);
            }
        }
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
    let (id, item) = match media_item(&state, &id) {
        Ok(found) => found,
        Err(response) => return response,
    };
    match crate::sync::artwork_for_item(&state, &id, item.as_ref(), &kind, q.w.clamp(120, 1920))
        .await
    {
        Ok(path) => match tokio::fs::read(&path).await {
            Ok(bytes) => Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "image/jpeg")
                .header(header::CACHE_CONTROL, "public, max-age=604800")
                .body(axum::body::Body::from(bytes))
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()),
            Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e),
        },
        Err(e) if e.is::<crate::sync::ArtworkMissing>() => StatusCode::NOT_FOUND.into_response(),
        Err(e)
            if item.is_none()
                && matches!(
                    e.downcast_ref::<reqwest::Error>()
                        .and_then(reqwest::Error::status),
                    Some(StatusCode::BAD_REQUEST | StatusCode::INTERNAL_SERVER_ERROR)
                ) =>
        {
            error(StatusCode::NOT_FOUND, "item not found")
        }
        Err(e) => api_err(e),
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
    // Never drop a guest silently: the list would claim films are unseen by everyone.
    let mut exclude_ids = Vec::new();
    if !req.other_users.is_empty() {
        let users = match state.client_and_user().await {
            Ok((jf, _)) => jf.list_users().await.map(|users| (jf, users)),
            Err(e) => Err(e),
        };
        let (jf, users) = match users {
            Ok(v) => v,
            Err(e) => return api_err(e),
        };
        let mut guests = Vec::new();
        let mut unknown = Vec::new();
        for name in req.other_users.iter().map(|n| n.trim()) {
            match users
                .iter()
                .find(|u| u.id == name || u.name.eq_ignore_ascii_case(name))
            {
                Some(u) if !guests.contains(&&u.id) => guests.push(&u.id),
                Some(_) => {}
                None => unknown.push(format!("'{name}'")),
            }
        }
        if !unknown.is_empty() {
            return bad_req(format!("unknown Jellyfin users: {}", unknown.join(", ")));
        }
        for id in guests {
            match jf.fetch_user_played_ids(id).await {
                Ok(played) => exclude_ids.extend(played),
                Err(e) => return api_err(e),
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

/// Positions below this do not count as resuming, matching the decider.
const RESUME_AFTER_SECS: f64 = 10.0;

async fn get_track_decision(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    let mut item = match find_item(&state, &id) {
        Ok(item) => item,
        Err(resp) => return resp,
    };
    if let Ok(db) = state.db.lock()
        && let Some(chosen) = stored_override(&db, &item)
    {
        return Json(chosen).into_response();
    }
    if item.position_secs > RESUME_AFTER_SECS {
        refresh_server_defaults(&state, &mut item).await;
    }
    if let Ok(db) = state.db.lock()
        && let Some(cached) = stored_inference(&db, &item)
    {
        return Json(cached).into_response();
    }
    let (key, model) = {
        let cfg = state.config.read().await;
        (cfg.resolve_decider_key(), cfg.decider.model.clone())
    };
    let decision = decider::decide_tracks(&item, key.as_deref(), model.as_deref()).await;
    if let Ok(db) = state.db.lock() {
        // The user may have picked a track while the model was thinking.
        if let Some(chosen) = stored_override(&db, &item) {
            return Json(chosen).into_response();
        }
        if let Err(e) = db.save_track_decision(&decision, false) {
            tracing::warn!(error = %e, "could not cache track decision");
        }
    }
    Json(decision).into_response()
}

/// Another client may have changed tracks since the last sync. Keeps the synced defaults when
/// Jellyfin is slow, offline, or describes a different file than the catalog does.
async fn refresh_server_defaults(state: &AppState, item: &mut MediaItem) {
    const TTL: Duration = Duration::from_secs(60);
    // Serialize refreshes for one item only. Removing a slot during a fetch also
    // prevents the in-flight response from repopulating an invalidated entry.
    let slot = {
        let Ok(mut cache) = state.server_defaults.lock() else {
            return;
        };
        if cache.len() >= 128 && !cache.contains_key(&item.id) {
            cache.retain(|_, slot| {
                Arc::get_mut(slot).is_none_or(|slot| {
                    slot.get_mut()
                        .as_ref()
                        .is_some_and(|(at, _)| at.elapsed() < TTL)
                })
            });
        }
        cache.entry(item.id.clone()).or_default().clone()
    };
    let mut cached = slot.lock().await;
    if let Some((at, info)) = cached.as_ref()
        && at.elapsed() < TTL
    {
        apply_server_defaults(item, info);
        return;
    }
    let fetch = async {
        let (jf, user) = state.client_and_user().await?;
        jf.fetch_playback_info(&user, &item.id).await
    };
    let info = match tokio::time::timeout(Duration::from_secs(2), fetch).await {
        Ok(Ok(info)) => info,
        Ok(Err(e)) => {
            tracing::debug!(item_id = %item.id, error = %e, "using synced track defaults");
            return;
        }
        Err(_) => {
            tracing::debug!(item_id = %item.id, "playback info timed out, using synced track defaults");
            return;
        }
    };
    apply_server_defaults(item, &info);
    *cached = Some((Instant::now(), info));
}

fn apply_server_defaults(item: &mut MediaItem, info: &runefin_core::PlaybackInfo) {
    let source_id = item.media_source_id.as_deref().unwrap_or(&item.id);
    let Some(source) = info.media_sources.iter().find(|s| s.id == source_id) else {
        return;
    };
    let same_stream = |kind: &str, index: i32| {
        let at = |streams: &[MediaStream]| {
            streams
                .iter()
                .find(|s| s.index == index && s.stream_type == kind)
                .cloned()
        };
        at(&item.streams)
            .zip(at(&source.streams))
            .is_some_and(|(a, b)| same_track(&a, &b))
    };
    let audio = source.default_audio_index;
    let subtitle = source.default_subtitle_index;
    let audio_ok = audio.is_none_or(|i| same_stream("Audio", i));
    let subtitle_ok = subtitle.is_none_or(|i| i == -1 || same_stream("Subtitle", i));
    if audio_ok {
        item.default_audio_index = audio;
    }
    if subtitle_ok {
        item.default_subtitle_index = subtitle;
    }
}

fn stored_inference(db: &Db, item: &MediaItem) -> Option<TrackDecision> {
    db.get_track_decision(&item.id, None)
        .ok()
        .flatten()
        .filter(|d| {
            d.source != "user_override" && d.stream_signature == decider::decision_signature(item)
        })
}

/// The user's choice for this item, else for its series, with indexes valid for this file.
fn stored_override(db: &Db, item: &MediaItem) -> Option<TrackDecision> {
    let own = db.get_track_decision(&item.id, None);
    // No item has an empty id, so this reads the series scope alone.
    let series = item
        .series_id
        .as_deref()
        .map_or(Ok(None), |sid| db.get_track_decision("", Some(sid)));
    [own, series]
        .into_iter()
        .filter_map(|row| row.ok().flatten())
        .filter(|d| d.source == "user_override")
        .find_map(|d| rebind_override(db, item, d))
}

/// Indexes only mean something in the file they were picked from. For any other layout, find
/// that file and match its tracks by description. `None` if a track has no single counterpart.
fn rebind_override(db: &Db, item: &MediaItem, mut d: TrackDecision) -> Option<TrackDecision> {
    let made_from = |streams: &[MediaStream]| {
        d.stream_signature == decider::stream_signature(streams)
            || d.stream_signature == v1_signature(streams)
    };
    let slots = [
        ("Audio", d.audio_index),
        ("Subtitle", d.subtitle_index),
        ("Subtitle", d.secondary_subtitle_index),
    ];
    let bound: Vec<Option<i32>> = if made_from(&item.streams) {
        if slots
            .iter()
            .any(|(kind, i)| i.is_some_and(|i| stream_at(&item.streams, kind, i).is_none()))
        {
            return None;
        }
        slots.iter().map(|(_, index)| *index).collect()
    } else {
        // The row's item id can predate its latest pick, so check the rest of the series too.
        let source = db
            .get_item(&d.item_id)
            .ok()
            .flatten()
            .filter(|i| made_from(&i.streams))
            .or_else(|| {
                let series = item.series_id.as_deref()?;
                let detail = db.item_detail(series).ok().flatten()?;
                detail.episodes.into_iter().find(|e| made_from(&e.streams))
            })?;
        slots
            .iter()
            .map(|(kind, index)| {
                let Some(index) = *index else {
                    return Some(None);
                };
                let picked = stream_at(&source.streams, kind, index)?;
                let mut matches = item.streams.iter().filter(|s| same_track(picked, s));
                let only = matches.next()?;
                matches.next().is_none().then_some(Some(only.index))
            })
            .collect::<Option<_>>()?
    };
    d.item_id = item.id.clone();
    d.series_id = item.series_id.clone();
    d.audio_index = bound[0];
    d.subtitle_index = bound[1];
    d.secondary_subtitle_index = bound[2];
    d.stream_signature = decider::stream_signature(&item.streams);
    Some(d)
}

/// The signature format stored by the first release.
fn v1_signature(streams: &[MediaStream]) -> String {
    let mut parts: Vec<String> = streams
        .iter()
        .filter(|s| s.stream_type == "Audio" || s.stream_type == "Subtitle")
        .map(|s| {
            format!(
                "{}:{}:{}:{}:{}",
                &s.stream_type[..1],
                s.index,
                s.language.as_deref().unwrap_or("und"),
                s.codec,
                s.display_title
            )
        })
        .collect();
    parts.sort();
    parts.join("|")
}

fn stream_at<'a>(streams: &'a [MediaStream], kind: &str, index: i32) -> Option<&'a MediaStream> {
    streams
        .iter()
        .find(|s| s.index == index && s.stream_type == kind)
}

/// Same track by everything except its position in the file.
fn same_track(a: &MediaStream, b: &MediaStream) -> bool {
    a.stream_type == b.stream_type
        && a.codec == b.codec
        && a.language == b.language
        && a.title == b.title
        && a.channels == b.channels
        && a.is_forced == b.is_forced
        && a.is_external == b.is_external
        && a.is_hearing_impaired == b.is_hearing_impaired
}

/// Keeps an explicit `null` (`Some(None)`) apart from an absent field (`None`).
fn present<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Option<i32>>, D::Error> {
    Option::deserialize(d).map(Some)
}

/// An absent slot keeps its current track. `null` or -1 turns subtitles off, or leaves audio to
/// the player.
#[derive(Deserialize)]
struct TrackOverrideReq {
    #[serde(default, deserialize_with = "present")]
    audio_index: Option<Option<i32>>,
    #[serde(default, deserialize_with = "present")]
    subtitle_index: Option<Option<i32>>,
    #[serde(default, deserialize_with = "present")]
    secondary_subtitle_index: Option<Option<i32>>,
    #[serde(default = "yes_bool")]
    series_wide: bool,
}

async fn post_track_override(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<TrackOverrideReq>,
) -> Response {
    let item = match find_item(&state, &id) {
        Ok(item) => item,
        Err(resp) => return resp,
    };
    for (kind, slot) in [
        ("Audio", req.audio_index),
        ("Subtitle", req.subtitle_index),
        ("Subtitle", req.secondary_subtitle_index),
    ] {
        if let Some(Some(index)) = slot
            && index != -1
            && stream_at(&item.streams, kind, index).is_none()
        {
            return bad_req(format!(
                "stream {index} is not {} track of this item",
                if kind == "Audio" {
                    "an audio"
                } else {
                    "a subtitle"
                }
            ));
        }
    }
    // Without a key this only ranks locally; it never calls the model.
    let ranked = decider::decide_tracks(&item, None, None).await;
    let Ok(db) = state.db.lock() else {
        return error(StatusCode::INTERNAL_SERVER_ERROR, "db lock");
    };
    let base = stored_override(&db, &item)
        .or_else(|| stored_inference(&db, &item))
        .unwrap_or(ranked);
    let pick = |slot: Option<Option<i32>>, current| slot.map_or(current, |i| i.filter(|&i| i >= 0));
    let d = TrackDecision {
        item_id: item.id.clone(),
        series_id: item.series_id.clone(),
        audio_index: pick(req.audio_index, base.audio_index),
        subtitle_index: pick(req.subtitle_index, base.subtitle_index),
        secondary_subtitle_index: pick(req.secondary_subtitle_index, base.secondary_subtitle_index),
        reason: "manual selection (remembered)".into(),
        source: "user_override".into(),
        confidence: 1.0,
        stream_signature: decider::stream_signature(&item.streams),
    };
    // An existing choice for this item outranks the series row, so it has to change as well.
    let item_scoped = !req.series_wide
        || d.series_id.is_none()
        || matches!(db.get_track_decision(&item.id, None), Ok(Some(old)) if old.source == "user_override");
    let mut saved = Ok(());
    if item_scoped {
        saved = db.save_track_decision(&d, false);
    }
    if req.series_wide && d.series_id.is_some() {
        saved = saved.and_then(|()| db.save_track_decision(&d, true));
    }
    match saved {
        Ok(()) => {
            state.invalidate_defaults(&id);
            Json(d).into_response()
        }
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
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

/// `delivered` counts connected desktop apps only; other event subscribers cannot act on a command.
async fn post_playback_command(
    State(state): State<Arc<AppState>>,
    Json(cmd): Json<Value>,
) -> Json<Value> {
    let delivered = state.ui_clients.load(Ordering::SeqCst);
    state.emit("playback.command", cmd);
    Json(json!({ "ok": true, "delivered": delivered, "ui_connected": delivered > 0 }))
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
        state.invalidate_defaults(&req.item_id);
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
        Err(e) if e.is::<crate::proxy::DownloadBusy>() => error(StatusCode::CONFLICT, e),
        Err(e) => api_err(e),
    }
}

async fn post_download_season(
    State(state): State<Arc<AppState>>,
    Path((series_id, season)): Path<(String, i32)>,
) -> Response {
    let episodes = match state
        .db
        .lock()
        .map_err(|_| anyhow::anyhow!("db lock"))
        .and_then(|db| db.list_season_episodes(&series_id, season))
    {
        Ok(episodes) => episodes,
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, e),
    };
    if episodes.is_empty() {
        return error(
            StatusCode::NOT_FOUND,
            format!("no episodes of season {season} in the local catalog"),
        );
    }
    let (mut queued, mut skipped, mut failed) = (Vec::new(), Vec::new(), Vec::new());
    for ep in episodes {
        match crate::proxy::spawn_download(state.clone(), ep.id.clone()) {
            Ok(job) if job.status == "completed" => {
                skipped.push(json!({ "item_id": ep.id, "reason": "downloaded" }));
            }
            Ok(_) => queued.push(ep.id),
            Err(e) if e.is::<crate::proxy::DownloadBusy>() => {
                skipped.push(json!({ "item_id": ep.id, "reason": "downloading" }));
            }
            Err(e) => failed.push(json!({
                "item_id": ep.id,
                "error": sanitize_url_secrets(&e.to_string()),
            })),
        }
    }
    Json(json!({
        "ok": failed.is_empty(),
        "series_id": series_id,
        "season": season,
        "queued": queued,
        "skipped": skipped,
        "failed": failed,
    }))
    .into_response()
}

async fn delete_download(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    match crate::proxy::delete_download(&state, &id) {
        Ok(()) => {
            state.emit("download.removed", json!({ "item_id": id }));
            Json(json!({ "ok": true })).into_response()
        }
        Err(e) if e.is::<crate::proxy::DownloadBusy>() => error(StatusCode::CONFLICT, e),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

// ---- Clips & Ecosystem ----

#[derive(Deserialize)]
struct ClipReq {
    #[serde(flatten)]
    clip: ClipExportRequest,
    audio_index: Option<i32>,
    sub_delay_secs: Option<f64>,
}

/// Omitted tracks come from what is playing, then from the track the item would play with.
async fn post_clip_export(
    State(state): State<Arc<AppState>>,
    Json(ClipReq {
        clip: req,
        audio_index,
        sub_delay_secs,
    }): Json<ClipReq>,
) -> Response {
    let item = match find_item(&state, &req.item_id) {
        Ok(item) => item,
        Err(resp) => return resp,
    };
    let ranked = decider::decide_tracks(&item, None, None).await;
    let (usual, saved_delay) = match state.db.lock() {
        Ok(db) => (
            stored_override(&db, &item)
                .or_else(|| stored_inference(&db, &item))
                .unwrap_or(ranked),
            db.get_sub_delay(&item.id),
        ),
        Err(_) => return error(StatusCode::INTERNAL_SERVER_ERROR, "db lock"),
    };
    let live = {
        let pb = state.playback.read().await;
        (pb.active && pb.item_id.as_deref() == Some(item.id.as_str())).then(|| pb.clone())
    };
    let audio = audio_index
        .or_else(|| live.as_ref().and_then(|pb| pb.active_audio_jf_index))
        .or(usual.audio_index);
    let subtitle = if req.burn_subs {
        let index = req
            .subtitle_index
            .or_else(|| live.as_ref().and_then(|pb| pb.active_sub_jf_index))
            .or(usual.subtitle_index);
        match index.and_then(|i| stream_at(&item.streams, "Subtitle", i)) {
            Some(s) => Some(s),
            None => {
                return bad_req(
                    "no subtitle track to burn; select one or export without subtitles",
                );
            }
        }
    } else {
        None
    };
    let sidecar = subtitle.filter(|s| s.is_external);
    let embedded = subtitle.filter(|s| !s.is_external).map(|s| s.index);
    let mut tracks = match ClipTracks::resolve(&item.streams, audio, embedded) {
        Ok(tracks) => tracks,
        Err(e) => return bad_req(e),
    };
    tracks.sub_delay_secs = sub_delay_secs
        .or_else(|| live.as_ref().map(|pb| pb.sub_delay_secs))
        .unwrap_or(saved_delay);

    let name = uuid::Uuid::new_v4();
    let sidecar_file = match sidecar {
        Some(s) => {
            let ext = match s.codec.to_ascii_lowercase().as_str() {
                "ass" | "ssa" => "ass",
                "webvtt" | "vtt" => "vtt",
                _ => "srt",
            };
            let path = state.clips_dir.join(format!(".sub-{name}.{ext}"));
            if let Err(resp) = save_sidecar(&state, &item.id, s.index, &path).await {
                return resp;
            }
            tracks.subtitle = Some(ClipSubtitle::File(path.clone()));
            Some(path)
        }
        None => None,
    };

    // ffmpeg's arguments are visible to other processes, so read through our own proxy instead
    // of a Jellyfin URL with a token in it.
    let (base, zcmd) = {
        let cfg = state.config.read().await;
        (cfg.daemon_base_url(), cfg.ecosystem.zipline_cmd.clone())
    };
    let input = item
        .offline_path
        .clone()
        .filter(|p| std::path::Path::new(p).exists())
        .unwrap_or_else(|| format!("{base}/proxy/stream/{}", urlencoding::encode(&item.id)));
    let ts = chrono::Utc::now().format("%Y%m%d-%H%M%S");
    let short: String = item
        .id
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(8)
        .collect();
    let out_path = state
        .clips_dir
        .join(format!("clip-{short}-{ts}-{name}.mp4"));

    let res = tokio::task::spawn_blocking(move || {
        let res = ecosystem::export_clip_resolved(
            &input,
            &out_path,
            req.start_secs,
            req.end_secs,
            &tracks,
            req.upload_zipline,
            zcmd.as_deref(),
        );
        if let Some(path) = sidecar_file {
            let _ = std::fs::remove_file(path);
        }
        res
    })
    .await;

    match res {
        Ok(Ok(result)) => Json(result).into_response(),
        Ok(Err(e)) => api_err(e),
        Err(e) => api_err(e),
    }
}

/// Fetches an external subtitle the same way the player does, offline copy included.
async fn save_sidecar(
    state: &Arc<AppState>,
    item_id: &str,
    index: i32,
    path: &std::path::Path,
) -> Result<(), Response> {
    let resp = crate::subtitle::handler(State(state.clone()), Path((item_id.to_string(), index)))
        .await
        .map_err(|status| error(status, "could not load the external subtitle"))?;
    let bytes = axum::body::to_bytes(resp.into_body(), 16 * 1024 * 1024)
        .await
        .map_err(api_err)?;
    tokio::fs::write(path, bytes)
        .await
        .map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, e))
}

#[derive(Deserialize)]
struct MalSyncBody {
    #[serde(default)]
    apply: bool,
    /// Writing to MyAnimeList takes an explicit `false`.
    #[serde(default = "yes_bool")]
    dry_run: bool,
}

async fn post_mal_sync(
    State(state): State<Arc<AppState>>,
    Json(req): Json<MalSyncBody>,
) -> Response {
    let eco = state.config.read().await.ecosystem.clone();
    let res =
        tokio::task::spawn_blocking(move || ecosystem::run_mal_sync(&eco, req.apply, req.dry_run))
            .await;
    match res {
        Ok(Ok(out)) => Json(json!({
            "ok": true,
            "output": out,
            "applied": req.apply && !req.dry_run,
        }))
        .into_response(),
        Ok(Err(e)) => api_err(e),
        Err(e) => api_err(e),
    }
}

/// Queues an English subtitle search. Bazarr does not report whether it finds anything.
async fn post_bazarr_search(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    let item = match find_item(&state, &id) {
        Ok(item) => item,
        Err(resp) => return resp,
    };
    if item.is_youtube || !matches!(item.item_type.as_str(), "Movie" | "Episode") {
        return bad_req("Bazarr only searches movies and episodes");
    }
    let series = item
        .series_id
        .as_deref()
        .and_then(|sid| find_item(&state, sid).ok());
    let mut eco = state.config.read().await.ecosystem.clone();
    let configured = eco.bazarr_api_key.take();
    // `opa` blocks.
    let key = tokio::task::spawn_blocking(move || {
        configured
            .or_else(|| std::env::var("BAZARR_API_KEY").ok())
            .map(|k| k.trim().to_string())
            .filter(|k| !k.is_empty())
            .or_else(|| {
                runefin_core::config::read_opa_secret("op://Agents/BAZARR_API_KEY/credential").ok()
            })
    })
    .await
    .ok()
    .flatten();
    let Some(key) = key else {
        return api_err("no Bazarr API key configured (BAZARR_API_KEY or opa)");
    };
    let Some(base) = eco
        .bazarr_url
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty())
    else {
        return api_err("bazarr_url not configured");
    };
    let target = match bazarr_target(base, &key, &item, series.as_ref()).await {
        Ok(target) => target,
        Err(resp) => return resp,
    };
    eco.bazarr_api_key = Some(key);
    match ecosystem::bazarr_search(&eco, target).await {
        Ok(()) => (
            StatusCode::ACCEPTED,
            Json(json!({ "ok": true, "queued": true, "item_id": item.id })),
        )
            .into_response(),
        Err(e) => api_err(e),
    }
}

/// Finds Bazarr's own ids for a catalog item, by file path and then by provider id.
async fn bazarr_target(
    base: &str,
    key: &str,
    item: &MediaItem,
    series: Option<&MediaItem>,
) -> Result<BazarrTarget, Response> {
    let path_is = |row: &Value, path: Option<&str>| {
        row["path"]
            .as_str()
            .zip(path)
            .is_some_and(|(a, b)| library_path(a) == library_path(b))
    };
    let provider = |item: &MediaItem, name: &str| {
        item.provider_ids
            .iter()
            .find(|(k, v)| k.eq_ignore_ascii_case(name) && !v.is_empty())
            .map(|(_, v)| v.clone())
    };
    let id = |row: &Value, field: &str| {
        row[field]
            .as_i64()
            .ok_or_else(|| api_err(format!("Bazarr sent no {field}")))
    };

    if item.item_type == "Movie" {
        let rows = bazarr_rows(base, key, "movies", &[]).await?;
        let imdb = provider(item, "imdb");
        let row = only_match(&rows, &|r| path_is(r, item.path.as_deref()), &|r| {
            imdb.is_some() && r["imdbId"].as_str() == imdb.as_deref()
        })?;
        return Ok(BazarrTarget::Movie {
            radarr_id: id(row, "radarrId")?,
        });
    }

    let Some(series) = series else {
        return Err(error(
            StatusCode::NOT_FOUND,
            "the episode's series is not in the catalog",
        ));
    };
    let rows = bazarr_rows(base, key, "series", &[]).await?;
    let tvdb = provider(series, "tvdb").and_then(|v| v.parse::<i64>().ok());
    let row = only_match(&rows, &|r| path_is(r, series.path.as_deref()), &|r| {
        tvdb.is_some() && r["tvdbId"].as_i64() == tvdb
    })?;
    let series_id = id(row, "sonarrSeriesId")?;
    let rows = bazarr_rows(base, key, "episodes", &[("seriesid[]", series_id)]).await?;
    let number = item.season_number.zip(item.episode_number);
    let row = only_match(&rows, &|r| path_is(r, item.path.as_deref()), &|r| {
        number.is_some_and(|(season, episode)| {
            r["season"] == json!(season) && r["episode"] == json!(episode)
        })
    })?;
    Ok(BazarrTarget::Episode {
        series_id,
        episode_id: id(row, "sonarrEpisodeId")?,
    })
}

/// Bazarr and Jellyfin mount the same library at different places.
fn library_path(path: &str) -> &str {
    let path = path.trim_end_matches('/');
    ["/srv/media/library/", "/media/"]
        .iter()
        .find_map(|root| path.strip_prefix(root))
        .unwrap_or(path)
}

/// The single row matching the first test, or failing that the second. Never guesses.
fn only_match<'a>(
    rows: &'a [Value],
    first: &dyn Fn(&Value) -> bool,
    second: &dyn Fn(&Value) -> bool,
) -> Result<&'a Value, Response> {
    for test in [first, second] {
        let mut hits = rows.iter().filter(|r| test(r));
        if let Some(row) = hits.next() {
            return match hits.next() {
                None => Ok(row),
                Some(_) => Err(error(
                    StatusCode::CONFLICT,
                    "several Bazarr entries match this item",
                )),
            };
        }
    }
    Err(error(
        StatusCode::NOT_FOUND,
        "Bazarr does not know this item",
    ))
}

async fn bazarr_rows(
    base: &str,
    key: &str,
    kind: &str,
    query: &[(&str, i64)],
) -> Result<Vec<Value>, Response> {
    let fetch = async {
        // A followed redirect would hand the key to the login proxy.
        let resp = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .build()?
            .get(format!("{}/api/{kind}", base.trim_end_matches('/')))
            .header("X-API-KEY", key)
            .query(query)
            .send()
            .await
            .map_err(reqwest::Error::without_url)?;
        let status = resp.status();
        anyhow::ensure!(
            status == reqwest::StatusCode::OK,
            "Bazarr answered {status} when listing {kind}"
        );
        let mut body: Value = resp.json().await.map_err(reqwest::Error::without_url)?;
        match body["data"].take() {
            Value::Array(rows) => Ok(rows),
            _ => anyhow::bail!("unexpected Bazarr response when listing {kind}"),
        }
    };
    fetch.await.map_err(api_err)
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

/// Checks the target against a fresh session list, since Jellyfin accepts commands for sessions
/// that cannot act on them.
async fn cast_target(
    state: &AppState,
    target: &str,
) -> Result<(JellyfinClient, RemoteSession), Response> {
    let (jf, _) = state.client_and_user().await.map_err(api_err)?;
    let list = jf.list_sessions().await.map_err(api_err)?;
    match sessions::resolve(&list, target) {
        Ok(session) => Ok((jf, session.clone())),
        Err(TargetError::NotFound) => Err(error(StatusCode::NOT_FOUND, "session not found")),
        Err(TargetError::NotControllable(_)) => Err(error(
            StatusCode::CONFLICT,
            "session does not accept remote control",
        )),
        Err(TargetError::Ambiguous(ids)) => Err(error(
            StatusCode::CONFLICT,
            format!("several sessions match, use an id: {}", ids.join(", ")),
        )),
    }
}

/// `dispatched` means Jellyfin accepted the command, not that the device obeyed.
fn cast_result(session: &RemoteSession, res: anyhow::Result<()>) -> Response {
    match res {
        Ok(()) => Json(json!({
            "ok": true,
            "dispatched": true,
            "session": {
                "id": session.id,
                "user_name": session.user_name,
                "device_name": session.device_name,
            },
        }))
        .into_response(),
        Err(e) => api_err(e),
    }
}

#[derive(Deserialize)]
struct CastPlayReq {
    item_ids: Vec<String>,
    start_secs: Option<f64>,
    audio_index: Option<i32>,
    subtitle_index: Option<i32>,
}

async fn post_cast_play(
    State(state): State<Arc<AppState>>,
    Path(session_id): Path<String>,
    Json(req): Json<CastPlayReq>,
) -> Response {
    if req.audio_index.is_some_and(|i| i < 0) || req.subtitle_index.is_some_and(|i| i < -1) {
        return bad_req("invalid stream index");
    }
    let (jf, session) = match cast_target(&state, &session_id).await {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let res = jf
        .cast_play_items_with_tracks(
            &session.id,
            &req.item_ids,
            req.start_secs,
            req.audio_index,
            req.subtitle_index,
        )
        .await;
    cast_result(&session, res)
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
    let (jf, session) = match cast_target(&state, &session_id).await {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let res = jf
        .cast_playstate(&session.id, &req.command, req.seek_secs)
        .await;
    cast_result(&session, res)
}

async fn post_cast_stop(
    State(state): State<Arc<AppState>>,
    Path(session_id): Path<String>,
) -> Response {
    let (jf, session) = match cast_target(&state, &session_id).await {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    cast_result(&session, jf.cast_stop(&session.id).await)
}

#[derive(Deserialize)]
struct CastVolumeReq {
    volume: i64,
}

async fn post_cast_volume(
    State(state): State<Arc<AppState>>,
    Path(session_id): Path<String>,
    Json(req): Json<CastVolumeReq>,
) -> Response {
    let Some(volume) = u8::try_from(req.volume).ok().filter(|v| *v <= 100) else {
        return bad_req("volume must be between 0 and 100");
    };
    let (jf, session) = match cast_target(&state, &session_id).await {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let supported = session
        .supported_commands
        .as_ref()
        .is_some_and(|all| all.iter().any(|c| c == "SetVolume"));
    if !supported {
        return error(
            StatusCode::CONFLICT,
            "session does not support volume control",
        );
    }
    cast_result(&session, jf.cast_set_volume(&session.id, volume).await)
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
    if req.text.trim().is_empty() {
        return bad_req("message text cannot be empty");
    }
    let (jf, session) = match cast_target(&state, &session_id).await {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let res = jf.cast_message(&session.id, &req.header, &req.text).await;
    cast_result(&session, res)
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
    let mut errors = serde_json::Map::new();
    let overview = AdminOverview {
        server: section(&mut errors, "server", server),
        sessions: section(&mut errors, "sessions", sessions),
        transcoding_count: 0,
        libraries: section(&mut errors, "libraries", libraries),
        users: section(&mut errors, "users", users),
        tasks: section(&mut errors, "tasks", tasks),
        plugins: section(&mut errors, "plugins", plugins),
        api_keys: mask_api_keys(section(&mut errors, "api_keys", api_keys)),
        logs: section(&mut errors, "logs", logs),
    };
    if errors.len() == 8 {
        return api_err(errors["server"].as_str().unwrap_or("Jellyfin unavailable"));
    }
    let transcoding = overview.sessions.iter().filter(|s| s.is_transcoding);
    let transcoding_count = transcoding.count();
    let mut body = json!(overview);
    body["transcoding_count"] = json!(transcoding_count);
    // Lets clients tell a failed section from an empty one.
    body["errors"] = Value::Object(errors);
    Json(body).into_response()
}

fn section<T: Default>(
    errors: &mut serde_json::Map<String, Value>,
    name: &str,
    res: anyhow::Result<T>,
) -> T {
    res.unwrap_or_else(|e| {
        errors.insert(name.into(), json!(sanitize_url_secrets(&e.to_string())));
        T::default()
    })
}

fn mask_secret(secret: &str) -> String {
    let chars: Vec<char> = secret.chars().collect();
    // Four characters would give away most of a short secret.
    let tail = if chars.len() >= 12 {
        chars.len() - 4
    } else {
        chars.len()
    };
    format!("••••••••{}", chars[tail..].iter().collect::<String>())
}

fn mask_api_keys(mut keys: Vec<ApiKeyInfo>) -> Vec<ApiKeyInfo> {
    for key in &mut keys {
        key.access_token = mask_secret(&key.access_token);
    }
    keys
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

#[derive(Deserialize)]
struct PasswordReq {
    password: String,
}

/// Signs the user out of their devices.
async fn post_admin_user_password(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<PasswordReq>,
) -> Response {
    if req.password.trim().is_empty() {
        return bad_req("password cannot be blank");
    }
    let Ok((jf, _)) = state.client_and_user().await else {
        return api_err("Jellyfin unavailable");
    };
    match jf.admin_reset_user_password(&id, &req.password).await {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => api_err(e),
    }
}

async fn get_admin_api_keys(State(state): State<Arc<AppState>>) -> Response {
    let Ok((jf, _)) = state.client_and_user().await else {
        return api_err("Jellyfin unavailable");
    };
    match jf.admin_list_api_keys().await {
        Ok(k) => Json(mask_api_keys(k)).into_response(),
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

/// Accepts a full key or the masked form from the list, if only one key has that mask.
async fn delete_admin_api_key(
    State(state): State<Arc<AppState>>,
    Path(key): Path<String>,
) -> Response {
    let Ok((jf, _)) = state.client_and_user().await else {
        return api_err("Jellyfin unavailable");
    };
    let key = if key.starts_with('•') {
        let keys = match jf.admin_list_api_keys().await {
            Ok(keys) => keys,
            Err(e) => return api_err(e),
        };
        let mut hits = keys
            .into_iter()
            .map(|k| k.access_token)
            .filter(|token| mask_secret(token) == key);
        match (hits.next(), hits.next()) {
            (Some(token), None) => token,
            (None, _) => return error(StatusCode::NOT_FOUND, "API key not found"),
            _ => {
                return error(
                    StatusCode::CONFLICT,
                    "several API keys share this mask; revoke with the full key",
                );
            }
        }
    } else {
        key
    };
    if key == jf.api_key() {
        return error(StatusCode::CONFLICT, "runefind is using this API key");
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn stream(index: i32, kind: &str, lang: &str) -> MediaStream {
        MediaStream {
            index,
            stream_type: kind.into(),
            codec: if kind == "Audio" { "aac" } else { "ass" }.into(),
            language: Some(lang.into()),
            ..Default::default()
        }
    }

    fn episode(id: &str, streams: Vec<MediaStream>) -> MediaItem {
        MediaItem {
            id: id.into(),
            item_type: "Episode".into(),
            series_id: Some("show".into()),
            streams,
            ..Default::default()
        }
    }

    fn state_with(items: &[MediaItem]) -> Arc<AppState> {
        let mut db = Db::open_in_memory().unwrap();
        db.upsert_items_batch(items).unwrap();
        let dir = std::env::temp_dir().join(format!("runefind-api-{}", uuid::Uuid::new_v4()));
        AppState::isolated(Config::default(), db, dir)
    }

    async fn call(
        state: &Arc<AppState>,
        req: axum::http::request::Builder,
        body: Value,
    ) -> (u16, Value) {
        use tower::ServiceExt;
        let req = req
            .header(header::CONTENT_TYPE, "application/json")
            .body(axum::body::Body::from(body.to_string()))
            .unwrap();
        let resp = router(state.clone()).oneshot(req).await.unwrap();
        let status = resp.status().as_u16();
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
            .await
            .unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or_default())
    }

    #[test]
    fn config_identity_changes_retire_cached_handles() {
        let base = Config::default();
        assert!(!identity_changed(&base, &base.clone()));
        let mut irrelevant = base.clone();
        irrelevant.daemon_addr = "127.0.0.1:9999".into();
        irrelevant.dark_mode = !base.dark_mode;
        irrelevant.ecosystem.bazarr_url = Some("https://bazarr.example".into());
        assert!(!identity_changed(&base, &irrelevant));
        let changes: [fn(&mut Config); 5] = [
            |c| c.jellyfin_url = "https://other.example".into(),
            |c| c.jellyfin_user = "other".into(),
            |c| c.jellyfin_api_key = Some("new".into()),
            |c| c.ecosystem.seerr_url = Some("https://seerr.example".into()),
            |c| c.ecosystem.seerr_api_key = Some("new".into()),
        ];
        for change in changes {
            let mut next = base.clone();
            change(&mut next);
            assert!(identity_changed(&base, &next));
        }
    }

    #[test]
    fn only_loopback_addresses_are_accepted() {
        for ok in [
            "127.0.0.1:7878",
            "localhost:1",
            "http://127.0.0.1:7878/",
            "[::1]:9",
        ] {
            assert!(loopback_addr(ok).unwrap().ip().is_loopback(), "{ok}");
        }
        for bad in [
            "0.0.0.0:7878",
            "192.168.1.2:80",
            "example.com:80",
            "7878",
            "",
        ] {
            assert!(loopback_addr(bad).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn web_pages_are_refused() {
        let state = state_with(&[]);
        for (name, value, status) in [
            ("host", "127.0.0.1:7878", 200),
            ("host", "[::1]:7878", 200),
            ("host", "localhost", 200),
            ("host", "evil.example:7878", 403),
            ("origin", "https://evil.example", 403),
            ("sec-fetch-site", "cross-site", 403),
        ] {
            let req = Request::get("/health").header(name, value);
            assert_eq!(
                call(&state, req, json!({})).await.0,
                status,
                "{name}: {value}"
            );
        }
    }

    #[test]
    fn secrets_are_masked() {
        assert_eq!(mask_secret("0123456789abcdef"), "••••••••cdef");
        assert_eq!(mask_secret("short"), "••••••••");
    }

    #[tokio::test]
    async fn config_hides_every_key() {
        let state = state_with(&[]);
        for secret in config_secrets(&mut *state.config.write().await) {
            *secret = Some("s3cret".into());
        }
        let (_, cfg) = call(&state, Request::get("/config"), json!({})).await;
        assert!(!cfg.to_string().contains("s3cret"));
        assert_eq!(cfg["ecosystem"]["bazarr_api_key"], HIDDEN);
    }

    #[test]
    fn stored_keys_stay_with_their_server() {
        let current = Config {
            jellyfin_url: "https://jf.example".into(),
            jellyfin_api_key: Some("stored".into()),
            ..Default::default()
        };
        let check = |url: &str, key: Option<&str>| {
            let mut incoming = current.clone();
            incoming.jellyfin_url = url.into();
            incoming.jellyfin_api_key = key.map(Into::into);
            redirected_secret(&current, &incoming)
        };
        assert_eq!(check("https://jf.example/", Some(HIDDEN)), None);
        assert_eq!(check("https://other.example", Some("new key")), None);
        for (url, key) in [
            ("https://other.example", Some(HIDDEN)),
            ("https://other.example", None),
            ("http://jf.example", Some(HIDDEN)),
            ("https://jf.example@other.example", Some(HIDDEN)),
            ("https://jf.example", None),
            ("https://jf.example", Some(" ")),
        ] {
            assert_eq!(check(url, key), Some("Jellyfin"), "{url} {key:?}");
        }
        // Seerr and Bazarr keys can come from the environment without being in the config.
        let mut incoming = current.clone();
        incoming.jellyfin_api_key = Some(HIDDEN.into());
        assert_eq!(redirected_secret(&current, &incoming), None);
        incoming.ecosystem.bazarr_url = Some("https://other.example".into());
        assert_eq!(redirected_secret(&current, &incoming), Some("Bazarr"));
    }

    #[tokio::test]
    async fn commands_report_whether_an_app_is_listening() {
        let state = state_with(&[]);
        let send = || {
            call(
                &state,
                Request::post("/playback/command"),
                json!({ "cmd": "ping" }),
            )
        };
        assert_eq!(
            send().await.1,
            json!({ "ok": true, "delivered": 0, "ui_connected": false })
        );
        let open = |client: Option<&str>| {
            events_sse(
                State(state.clone()),
                Query(EventsQuery {
                    client: client.map(Into::into),
                }),
            )
        };
        let watcher = open(None).await;
        assert_eq!(send().await.1["ui_connected"], false);
        let app = open(Some("ui")).await;
        assert_eq!(
            send().await.1,
            json!({ "ok": true, "delivered": 1, "ui_connected": true })
        );
        drop(app);
        assert_eq!(send().await.1["ui_connected"], false);
        drop(watcher);
    }

    #[tokio::test]
    async fn series_override_follows_the_track_not_its_index() {
        let same = episode(
            "e1",
            vec![
                stream(1, "Audio", "eng"),
                stream(2, "Audio", "jpn"),
                stream(3, "Subtitle", "eng"),
            ],
        );
        // An extra external file shifts every index.
        let shifted = episode(
            "e2",
            vec![
                stream(0, "Subtitle", "fra"),
                stream(2, "Audio", "eng"),
                stream(3, "Audio", "jpn"),
                stream(4, "Subtitle", "eng"),
            ],
        );
        let missing = episode("e3", vec![stream(1, "Audio", "eng")]);
        let show = MediaItem {
            id: "show".into(),
            item_type: "Series".into(),
            ..Default::default()
        };
        let state = state_with(&[same, shifted, missing, show]);
        let decide = |id: &str| {
            let req = Request::get(format!("/tracks/{id}/decide"));
            let state = state.clone();
            async move { call(&state, req, json!({})).await.1 }
        };
        // Cache an inference first: it must not outrank the later series choice.
        assert_ne!(decide("e2").await["source"], "user_override");

        let post = || Request::post("/tracks/e1/override");
        let body = json!({ "audio_index": 1, "subtitle_index": null });
        assert_eq!(call(&state, post(), body).await.0, 200);
        let d = decide("e2").await;
        assert_eq!(d["source"], "user_override");
        assert_eq!(
            (&d["item_id"], &d["audio_index"]),
            (&json!("e2"), &json!(2))
        );
        assert_eq!(d["subtitle_index"], Value::Null);

        // Absent slots keep their track.
        let (_, d) = call(&state, post(), json!({ "subtitle_index": 3 })).await;
        assert_eq!(
            (&d["audio_index"], &d["subtitle_index"]),
            (&json!(1), &json!(3))
        );
        assert_eq!(decide("e2").await["subtitle_index"], 4);
        assert_ne!(decide("e3").await["source"], "user_override");

        // The newest series-wide choice wins everywhere, including where the last one was made.
        state
            .server_defaults
            .lock()
            .unwrap()
            .entry("e2".into())
            .or_default();
        let from_e2 = Request::put("/tracks/e2/override");
        assert_eq!(
            call(&state, from_e2, json!({ "audio_index": 3 })).await.0,
            200
        );
        assert!(!state.server_defaults.lock().unwrap().contains_key("e2"));
        assert_eq!(decide("e1").await["audio_index"], 2);

        // Wrong kind or unknown index.
        for index in [1, 9] {
            let body = json!({ "subtitle_index": index });
            assert_eq!(call(&state, post(), body).await.0, 400);
        }
    }

    /// Serves canned upstream replies and records every non-GET request.
    async fn stub(
        routes: &'static [(&'static str, &'static str)],
    ) -> (String, Arc<std::sync::Mutex<Vec<String>>>) {
        let log = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = log.clone();
        let app = Router::new().fallback(move |req: Request| {
            let seen = seen.clone();
            async move {
                let path = req.uri().path().to_string();
                if req.method() != "GET" {
                    let line = format!("{} {}", req.method(), req.uri());
                    let body = axum::body::to_bytes(req.into_body(), 4096).await.unwrap();
                    let body = String::from_utf8_lossy(&body).to_string();
                    seen.lock().unwrap().push(format!("{line} {body}"));
                    return StatusCode::NO_CONTENT.into_response();
                }
                match routes.iter().find(|(p, _)| *p == path) {
                    Some((_, body)) => {
                        ([(header::CONTENT_TYPE, "application/json")], *body).into_response()
                    }
                    None => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
                }
            }
        });
        let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", tcp.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(tcp, app).await.unwrap() });
        (url, log)
    }

    #[tokio::test]
    async fn admin_room_and_cast_routes_check_before_acting() {
        let (url, log) = stub(&[
            ("/Users", r#"[{"Id":"u1","Name":"Sam"},{"Id":"u2","Name":"Broken"}]"#),
            ("/Users/u1/Items", r#"{"Items":[{"Id":"seen"}]}"#),
            ("/Auth/Keys", r#"{"Items":[{"AccessToken":"runefin-own-key-aaaa","AppName":"Runefin"},{"AccessToken":"other-secret-key-bbbb","AppName":"Other"}]}"#),
            ("/Sessions", r#"[{"Id":"tv","DeviceName":"TV","SupportsRemoteControl":true,"SupportedCommands":["SetVolume"]},{"Id":"old","DeviceName":"Old","SupportsRemoteControl":true,"SupportedCommands":[]}]"#),
        ])
        .await;
        let film = |id: &str| MediaItem {
            id: id.into(),
            item_type: "Movie".into(),
            ..Default::default()
        };
        let state = state_with(&[film("seen"), film("fresh")]);
        *state.jellyfin.write().await =
            Some(JellyfinClient::new(url, "runefin-own-key-aaaa").unwrap());
        *state.user_id.write().await = Some("me".into());
        let post = |path: &str, body: Value| {
            let req = Request::post(path.to_string());
            let state = state.clone();
            async move { call(&state, req, body).await }
        };

        let (status, films) = post("/room-filter", json!({ "other_users": ["sam"] })).await;
        assert_eq!((status, films[0]["id"].as_str()), (200, Some("fresh")));
        let (status, body) =
            post("/room-filter", json!({ "other_users": ["sam", "nobody"] })).await;
        assert_eq!(status, 400);
        assert!(body["error"].as_str().unwrap().contains("'nobody'"));
        assert_eq!(
            post("/room-filter", json!({ "other_users": ["Broken"] }))
                .await
                .0,
            502
        );

        for path in ["/admin/api-keys", "/admin/overview"] {
            let (status, body) = call(&state, Request::get(path), json!({})).await;
            assert_eq!(status, 200);
            let text = body.to_string();
            assert!(
                text.contains("••••••••bbbb") && !text.contains("secret-key"),
                "{text}"
            );
        }
        let (_, overview) = call(&state, Request::get("/admin/overview"), json!({})).await;
        assert!(overview["errors"]["plugins"].is_string());
        assert!(overview["errors"]["users"].is_null());

        let revoke = |mask: &str| {
            let path = format!("/admin/api-keys/{}", urlencoding::encode(mask));
            let state = state.clone();
            async move { call(&state, Request::delete(path), json!({})).await.0 }
        };
        assert_eq!(revoke("••••••••aaaa").await, 409);
        assert_eq!(revoke("runefin-own-key-aaaa").await, 409);
        assert_eq!(revoke("••••••••zzzz").await, 404);
        assert_eq!(
            post("/cast/tv/volume", json!({ "volume": 101 })).await.0,
            400
        );
        assert_eq!(
            post("/cast/old/volume", json!({ "volume": 40 })).await.0,
            409
        );
        assert_eq!(post("/cast/gone/stop", json!({})).await.0, 404);
        assert_eq!(
            post("/admin/users/u1/password", json!({ "password": " " }))
                .await
                .0,
            400
        );
        assert!(
            log.lock().unwrap().is_empty(),
            "a refused request reached Jellyfin"
        );

        assert_eq!(revoke("••••••••bbbb").await, 200);
        assert_eq!(
            post("/cast/tv/volume", json!({ "volume": 40 })).await.0,
            200
        );
        assert_eq!(post("/cast/tv/stop", json!({})).await.0, 200);
        assert_eq!(
            post("/admin/users/u1/password", json!({ "password": " pw " }))
                .await
                .0,
            200
        );
        let log = log.lock().unwrap();
        assert!(log[0].starts_with("DELETE /Auth/Keys/other-secret-key-bbbb"));
        assert!(
            log[1].starts_with("POST /Sessions/tv/Command") && log[1].contains(r#""Volume":"40""#)
        );
        assert!(log[2].starts_with("POST /Sessions/tv/Playing/Stop"));
        assert!(
            log[3].starts_with("POST /Users/Password?userId=u1") && log[3].contains(r#"" pw ""#)
        );
    }

    #[tokio::test]
    async fn bazarr_search_resolves_bazarrs_own_ids() {
        let (url, log) = stub(&[
            ("/api/movies", r#"{"data":[{"radarrId":7,"path":"/media/movies/A/a.mkv","imdbId":"tt1"}]}"#),
            ("/api/series", r#"{"data":[{"sonarrSeriesId":3,"path":"/elsewhere","tvdbId":42}]}"#),
            ("/api/episodes", r#"{"data":[{"sonarrEpisodeId":8,"season":1,"episode":1},{"sonarrEpisodeId":9,"season":1,"episode":2}]}"#),
        ])
        .await;
        let mut ep = episode("e2", vec![]);
        (ep.season_number, ep.episode_number) = (Some(1), Some(2));
        let state = state_with(&[
            MediaItem {
                id: "m".into(),
                item_type: "Movie".into(),
                path: Some("/srv/media/library/movies/A/a.mkv".into()),
                ..Default::default()
            },
            MediaItem {
                id: "show".into(),
                item_type: "Series".into(),
                provider_ids: [("Tvdb".to_string(), "42".to_string())].into(),
                ..Default::default()
            },
            ep,
            MediaItem {
                id: "unknown".into(),
                item_type: "Movie".into(),
                ..Default::default()
            },
        ]);
        {
            let mut cfg = state.config.write().await;
            cfg.ecosystem.bazarr_url = Some(url);
            cfg.ecosystem.bazarr_api_key = Some("fixture".into());
        }
        for (id, status) in [
            ("m", 202),
            ("e2", 202),
            ("unknown", 404),
            ("show", 400),
            ("nope", 404),
        ] {
            let req = Request::post(format!("/bazarr/search/{id}"));
            assert_eq!(call(&state, req, json!({})).await.0, status, "{id}");
        }
        let log = log.lock().unwrap();
        assert_eq!(log.len(), 2);
        assert!(log[0].starts_with("PATCH /api/movies/subtitles?radarrid=7&"));
        assert!(log[1].starts_with("PATCH /api/episodes/subtitles?seriesid=3&episodeid=9&"));
    }

    #[tokio::test]
    async fn clip_burns_an_external_subtitle_and_cleans_up() {
        let ffmpeg = |args: &[&str]| std::process::Command::new("ffmpeg").args(args).output();
        if ffmpeg(&["-version"]).is_err() {
            eprintln!("skipped: ffmpeg not installed");
            return;
        }
        let mut sub = stream(0, "Subtitle", "eng");
        sub.codec = "subrip".into();
        sub.is_external = true;
        let state = state_with(&[episode("e1", vec![sub, stream(2, "Audio", "eng")])]);
        let video = state.offline_dir.join("e1.mkv");
        let out = ffmpeg(&[
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=black:s=160x90:r=10:d=4",
            "-f",
            "lavfi",
            "-i",
            "sine=d=4",
            "-shortest",
            video.to_str().unwrap(),
        ])
        .unwrap();
        assert!(out.status.success());
        let subs = state.offline_dir.join("e1.mkv.subs");
        std::fs::create_dir(&subs).unwrap();
        std::fs::write(
            subs.join("e1.0.srt"),
            "1\n00:00:00,000 --> 00:00:04,000\nhi\n",
        )
        .unwrap();
        state
            .db
            .lock()
            .unwrap()
            .upsert_download(&runefin_core::DownloadJob {
                item_id: "e1".into(),
                title: String::new(),
                subtitle: String::new(),
                status: "completed".into(),
                bytes_downloaded: 1,
                total_bytes: 1,
                local_path: Some(video.display().to_string()),
                error: None,
                updated_at: String::new(),
            })
            .unwrap();

        let export = |subtitle: Value| {
            let body = json!({
                "item_id": "e1", "start_secs": 1.0, "end_secs": 2.0, "burn_subs": true,
                "subtitle_index": subtitle, "upload_zipline": false,
            });
            let state = state.clone();
            async move { call(&state, Request::post("/clips/export"), body).await }
        };
        assert_eq!(export(json!(2)).await.0, 400);
        let (status, clip) = export(json!(0)).await;
        assert_eq!(status, 200, "{clip}");
        assert!(std::path::Path::new(clip["local_path"].as_str().unwrap()).exists());
        assert_eq!(std::fs::read_dir(&state.clips_dir).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn favorite_post_validates_body_and_updates_local_state() {
        let mut movie = MediaItem {
            id: "m1".into(),
            name: "Arrival".into(),
            item_type: "Movie".into(),
            library_id: Some("lib".into()),
            ..Default::default()
        };
        let other = MediaItem {
            id: "m2".into(),
            name: "Dune".into(),
            item_type: "Movie".into(),
            library_id: Some("lib".into()),
            ..Default::default()
        };
        movie.is_favorite = false;
        let state = state_with(&[movie, other]);
        let post = |id: &str, body: Value| {
            let state = state.clone();
            let req = Request::post(format!("/items/{id}/favorite"));
            async move { call(&state, req, body).await }
        };
        for bad in [
            json!({}),
            json!({ "value": "yes" }),
            json!({ "value": true, "extra": 1 }),
            json!([]),
            json!(true),
        ] {
            assert_eq!(post("m1", bad.clone()).await.0, 400, "{bad}");
        }
        assert_eq!(post("missing", json!({ "value": true })).await.0, 404);
        assert!(
            !state
                .db
                .lock()
                .unwrap()
                .get_item("m1")
                .unwrap()
                .unwrap()
                .is_favorite
        );

        let mut events = state.events.subscribe();
        assert_eq!(post("m1", json!({ "value": true })).await.0, 200);
        let item = state.db.lock().unwrap().get_item("m1").unwrap().unwrap();
        assert!(item.is_favorite);
        let ev = events.try_recv().unwrap();
        assert_eq!(ev.kind, "item.updated");
        assert_eq!(
            (&ev.payload["item_id"], &ev.payload["favorite"]),
            (&json!("m1"), &json!(true))
        );
        let list = call(
            &state,
            Request::get("/libraries/lib/items?favorites=true"),
            json!({}),
        )
        .await;
        assert_eq!((list.0, list.1.as_array().unwrap().len()), (200, 1));
        assert_eq!(list.1[0]["id"], "m1");
        assert_eq!(
            call(
                &state,
                Request::get("/libraries/lib/items?favorites=false"),
                json!({})
            )
            .await
            .1
            .as_array()
            .unwrap()
            .len(),
            2
        );
    }

    #[tokio::test]
    async fn detail_and_segments_merge_jellyfin_with_inferred_and_sponsorblock() {
        let chapter = |start: f64, name: &str| runefin_core::models::Chapter {
            start_secs: start,
            name: name.into(),
        };
        let item = MediaItem {
            id: "e1".into(),
            name: "Episode".into(),
            item_type: "Episode".into(),
            runtime_secs: 1440.0,
            chapters: vec![chapter(100.0, "Opening"), chapter(190.0, "Episode")],
            segments: vec![MediaSegment {
                id: "sb-1".into(),
                kind: "Sponsor".into(),
                start_secs: 300.0,
                end_secs: 330.0,
                source: "sponsorblock".into(),
            }],
            ..Default::default()
        };
        let state = state_with(&[item]);
        let (url, _) = stub(&[(
            "/MediaSegments/e1",
            r#"{"Items":[{"Id":"jf-recap","Type":"Recap","StartTicks":100000000,"EndTicks":200000000}]}"#,
        )])
        .await;
        *state.jellyfin.write().await = Some(JellyfinClient::new(url, "fixture-key").unwrap());
        *state.user_id.write().await = Some("me".into());
        for path in ["/items/e1", "/items/e1/segments"] {
            let (status, body) = call(&state, Request::get(path), json!({})).await;
            assert_eq!(status, 200, "{path}");
            let segs = if path == "/items/e1" {
                body["item"]["segments"].clone()
            } else {
                body
            };
            let segs = segs.as_array().unwrap();
            assert!(
                segs.iter()
                    .any(|s| s["kind"] == "Recap" && s["source"] == "jellyfin")
            );
            assert!(
                segs.iter()
                    .any(|s| s["kind"] == "Intro" && s["source"] == "chapter"),
                "{path}: {segs:?}"
            );
            assert!(
                segs.iter()
                    .any(|s| s["id"] == "sb-1" && s["source"] == "sponsorblock")
            );
        }
    }

    #[test]
    fn bazarr_rows_must_match_exactly_one_item() {
        assert_eq!(
            library_path("/srv/media/library/movies/A/"),
            library_path("/media/movies/A")
        );
        let rows = [json!({ "id": 1 }), json!({ "id": 2 }), json!({ "id": 2 })];
        let is = |n: i64| move |r: &Value| r["id"] == json!(n);
        assert_eq!(only_match(&rows, &is(9), &is(1)).unwrap()["id"], 1);
        let status = |res: Result<&Value, Response>| res.unwrap_err().status();
        assert_eq!(
            status(only_match(&rows, &is(2), &is(1))),
            StatusCode::CONFLICT
        );
        assert_eq!(
            status(only_match(&rows, &is(8), &is(9))),
            StatusCode::NOT_FOUND
        );
    }
}
