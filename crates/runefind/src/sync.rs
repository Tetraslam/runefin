use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use futures_util::{SinkExt, StreamExt};
use reqwest::StatusCode;
use runefin_core::JellyfinClient;
use runefin_core::models::{MediaItem, ticks_to_secs};
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;
use tokio::task::JoinSet;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};

use crate::AppState;

// ---- Full catalog sync ----

/// Items written per database lock, so readers are not blocked for a whole library.
const UPSERT_CHUNK: usize = 100;

/// Performs a full catalog sync from Jellyfin into local SQLite + FTS5,
/// reconciles any offline pending progress first, and pre-warms the top Continue Watching items.
///
/// Passes never overlap. A caller that arrives during a pass shares its result.
pub async fn sync_all(state: Arc<AppState>) -> Result<usize> {
    let _pass = match state.sync_lock.try_lock() {
        Ok(guard) => guard,
        Err(_) => {
            let asked_ms = chrono::Utc::now().timestamp_millis();
            let guard = state.sync_lock.lock().await;
            if let Some(items) = pass_finished_since(&state, asked_ms) {
                return Ok(items);
            }
            guard
        }
    };
    run_sync(&state).await
}

fn pass_finished_since(state: &AppState, asked_ms: i64) -> Option<usize> {
    let db = state.db.lock().ok()?;
    let finished: i64 = db.get_meta("last_sync_epoch_ms")?.parse().ok()?;
    if finished < asked_ms {
        return None;
    }
    db.get_meta("last_sync_items")?.parse().ok()
}

async fn run_sync(state: &Arc<AppState>) -> Result<usize> {
    let (jf, user_id) = state.client_and_user().await?;

    // 1. Flush any offline progress mutations recorded while disconnected.
    flush_pending(state, &jf, &user_id).await?;

    // 2. Sync views & all items across Movies, Shows, YouTube.
    let views = jf.user_views(&user_id).await?;
    {
        let mut db = state.db.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        db.replace_libraries(&views)?;
    }

    let mut total_items = 0usize;
    for lib in &views {
        let fetch_started = chrono::Utc::now();
        let mut items = jf.fetch_library_items(&user_id, lib).await?;
        total_items += items.len();
        for chunk in items.chunks_mut(UPSERT_CHUNK) {
            let mut db = state.db.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
            // A large library takes a while to fetch. Do not roll back what was watched since.
            db.merge_watch_state(chunk, fetch_started)?;
            db.upsert_items_batch(chunk)?;
        }
    }

    let now_ms = chrono::Utc::now().timestamp_millis();
    {
        let db = state.db.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        db.set_meta("last_sync_items", &total_items.to_string())?;
        db.set_meta("last_sync_epoch_ms", &now_ms.to_string())?;
    }

    state.emit(
        "sync.updated",
        json!({ "items": total_items, "libraries": views.len(), "ts_ms": now_ms }),
    );

    // 3. Background pre-warm top 2 continue-watching / next-up items so clicking play is instant.
    let prewarm_ids: Vec<String> = {
        let db = state.db.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        let mut ids = Vec::new();
        if let Ok(cw) = db.continue_watching(2) {
            ids.extend(cw.into_iter().map(|i| i.id));
        }
        if ids.len() < 2
            && let Ok(nu) = db.next_up(2 - ids.len())
        {
            ids.extend(nu.into_iter().map(|i| i.id));
        }
        ids
    };
    for id in prewarm_ids {
        let st = state.clone();
        tokio::spawn(async move {
            if let Err(e) = crate::proxy::prewarm_item(st, id.clone()).await {
                tracing::debug!(item_id = %id, error = %e, "background prewarm skipped");
            }
        });
    }

    // Requests that were waiting on a local match just arrived.
    crate::seerr_api::emit_arrivals(state);

    Ok(total_items)
}

/// How often active Seerr requests are checked for download progress.
const SEERR_WATCH_INTERVAL: Duration = Duration::from_secs(25);

/// Polls Seerr for active requests and emits `seerr.updated` when download
/// progress, ETA or media status changes. No network work happens while the
/// linked account has no active request.
pub async fn watch_seerr(state: Arc<AppState>) {
    let mut ticker = tokio::time::interval(SEERR_WATCH_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        ticker.tick().await;
        let active = {
            let tracker = state
                .active_requests
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            tracker.has_active()
        };
        if !active {
            continue;
        }
        if let Err(error) = crate::seerr_api::refresh_requests(&state, true).await {
            tracing::debug!(error = %error.message(), "Seerr active request refresh failed");
        }
    }
}

async fn flush_pending(state: &AppState, jf: &JellyfinClient, user_id: &str) -> Result<()> {
    let pending = {
        let db = state.db.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        db.take_pending_progress()?
    };
    for entry in pending {
        let server = match jf.fetch_item(user_id, &entry.item_id).await {
            Ok(item) if normalize_id(&item.id) == normalize_id(&entry.item_id) => item,
            _ => continue,
        };
        if !pending_stale(entry.played, &entry.updated_at, &server) {
            let sent = match entry.played {
                Some(p) => jf.set_played(user_id, &entry.item_id, p).await,
                None => {
                    jf.report_playing_stopped(&entry.item_id, entry.position_secs)
                        .await
                }
            };
            if sent.is_err() {
                continue;
            }
        }
        let db = state.db.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        // Clears only what was sent or proven stale. Newer progress stays queued.
        db.acknowledge_progress(&entry)?;
    }
    Ok(())
}

fn rfc3339_ms(value: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|t| t.timestamp_millis())
}

/// An unfinished resume loses to a server that finished the item or played it later.
/// An explicit unwatch survives a finished server until the server is strictly newer.
fn pending_stale(played: Option<bool>, updated_at: &str, server: &MediaItem) -> bool {
    let server_newer = server
        .last_played_date
        .as_deref()
        .and_then(rfc3339_ms)
        .zip(rfc3339_ms(updated_at))
        .is_some_and(|(server_ms, pending_ms)| server_ms > pending_ms);
    server_newer || (played.is_none() && server.played)
}

fn pending_ids(db: &crate::db::Db) -> Result<HashSet<String>> {
    Ok(db
        .take_pending_progress()?
        .into_iter()
        .map(|entry| entry.item_id)
        .collect())
}

fn keep_watch_state(item: &mut MediaItem, local: &MediaItem) {
    item.position_secs = local.position_secs;
    item.played = local.played;
    item.last_played_date = local.last_played_date.clone();
}

fn same_watch_state(a: &MediaItem, b: &MediaItem) -> bool {
    a.position_secs == b.position_secs
        && a.played == b.played
        && a.last_played_date == b.last_played_date
}

// ---- Targeted refresh ----

/// Re-reads one catalog item from Jellyfin and emits `item.updated` if anything changed.
/// Items the catalog does not know are left to the next full sync.
pub async fn refresh_item(state: &AppState, item_id: &str) -> Result<()> {
    let load = || {
        let db = state.db.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        db.get_item(item_id)
    };
    let Some(before) = load()? else {
        return Ok(());
    };
    let (jf, user_id) = state.client_and_user().await?;
    let mut fresh = jf.fetch_item(&user_id, item_id).await?;
    anyhow::ensure!(fresh.id == item_id, "Jellyfin returned a different item");

    {
        let mut db = state.db.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        let Some(mut current) = db.get_item(item_id)? else {
            return Ok(());
        };
        if !same_watch_state(&before, &current) || pending_ids(&db)?.contains(item_id) {
            keep_watch_state(&mut fresh, &current);
        }
        fresh.library_id = current.library_id.clone();
        fresh.library_name = current.library_name.clone();
        fresh.is_youtube = current.is_youtube;
        if fresh.streams.is_empty() {
            fresh.streams = current.streams.clone();
        }
        // Download status is joined in on read and is not part of the catalog.
        current.offline_status = None;
        current.offline_path = None;
        if serde_json::to_value(&fresh)? == serde_json::to_value(&current)? {
            return Ok(());
        }
        db.upsert_items_batch(std::slice::from_ref(&fresh))?;
    }
    emit_item(state, &fresh);
    Ok(())
}

fn emit_item(state: &AppState, item: &MediaItem) {
    state.emit(
        "item.updated",
        json!({
            "item_id": item.id,
            "played": item.played,
            "favorite": item.is_favorite,
            "position_secs": item.position_secs,
        }),
    );
}

// ---- Live updates over the Jellyfin WebSocket ----

const BACKOFF_MIN: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(30);
const AUTH_RETRY: Duration = Duration::from_secs(60);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const KEEPALIVE: Duration = Duration::from_secs(15);
const SILENCE_LIMIT: Duration = Duration::from_secs(40);
/// A socket that lasted this long resets the backoff.
const STABLE_AFTER: Duration = Duration::from_secs(30);
/// How often steady remote playback is written to the catalog.
const PROGRESS_EVERY: Duration = Duration::from_secs(10);
/// Jellyfin applies its completion rules shortly after a session stops.
const STOP_SETTLE: Duration = Duration::from_millis(750);
const MAX_TARGETED: usize = 50;

/// Follows Jellyfin's WebSocket for as long as the daemon runs, reconnecting as needed.
/// Runs alongside the periodic [`sync_all`], which repairs anything missed here.
pub async fn listen_websocket(state: Arc<AppState>) {
    let mut events = state.events.subscribe();
    let mut live = Live::default();
    let mut backoff = BACKOFF_MIN;
    loop {
        let client = state.jellyfin.read().await.clone();
        let started = Instant::now();
        let wait = match &client {
            None => BACKOFF_MAX,
            Some(jf) => match run_socket(&state, jf, &mut live, &mut events).await {
                Ok(()) => {
                    // The account changed. Its sessions say nothing about the new one.
                    live = Live::default();
                    backoff = BACKOFF_MIN;
                    continue;
                }
                Err(e) if is_auth_failure(&e) => {
                    tracing::warn!("Jellyfin rejected the live update socket, check the API key");
                    AUTH_RETRY
                }
                Err(e) => {
                    if started.elapsed() >= STABLE_AFTER {
                        backoff = BACKOFF_MIN;
                    }
                    let wait = jittered(backoff);
                    backoff = (backoff * 2).min(BACKOFF_MAX);
                    tracing::debug!(error = %e, ?wait, "live update socket lost");
                    wait
                }
            },
        };
        let retry_at = Instant::now() + wait;
        while let Ok(event) = tokio::time::timeout_at(retry_at, events.recv()).await {
            if may_change_client(&event) && client_changed(&state, client.as_ref()).await {
                live = Live::default();
                backoff = BACKOFF_MIN;
                break;
            }
        }
    }
}

fn jittered(base: Duration) -> Duration {
    let unit = (uuid::Uuid::new_v4().as_u128() % 1000) as f64 / 1000.0;
    base.mul_f64(0.5 + unit / 2.0)
}

fn is_auth_failure(err: &anyhow::Error) -> bool {
    matches!(
        err.downcast_ref::<WsError>(),
        Some(WsError::Http(resp)) if matches!(resp.status().as_u16(), 401 | 403)
    )
}

fn may_change_client(event: &Result<runefin_core::models::DaemonEvent, RecvError>) -> bool {
    match event {
        Ok(ev) => ev.kind == "config.updated",
        Err(_) => true,
    }
}

async fn client_changed(state: &AppState, used: Option<&JellyfinClient>) -> bool {
    match (state.jellyfin.read().await.as_ref(), used) {
        (Some(now), Some(used)) => {
            now.base_url() != used.base_url() || now.api_key() != used.api_key()
        }
        (now, used) => now.is_some() != used.is_some(),
    }
}

/// `ws(s)://…/socket`. The token only travels in the `Authorization` header.
fn socket_request(jf: &JellyfinClient) -> Result<impl IntoClientRequest + Unpin + use<>> {
    let base = jf.base_url();
    let url = if let Some(rest) = base.strip_prefix("https://") {
        format!("wss://{rest}/socket")
    } else if let Some(rest) = base.strip_prefix("http://") {
        format!("ws://{rest}/socket")
    } else {
        anyhow::bail!("Jellyfin URL must start with http:// or https://");
    };
    let mut request = url.into_client_request()?;
    request
        .headers_mut()
        .insert(reqwest::header::AUTHORIZATION, jf.authorization_header());
    Ok(request)
}

/// Serves one connection. Returns `Ok` only when the configured client was replaced.
async fn run_socket(
    state: &Arc<AppState>,
    jf: &JellyfinClient,
    live: &mut Live,
    events: &mut tokio::sync::broadcast::Receiver<runefin_core::models::DaemonEvent>,
) -> Result<()> {
    let (_, user_id) = state.client_and_user().await?;
    let connect = tokio_tungstenite::connect_async(socket_request(jf)?);
    let (mut socket, _) = tokio::time::timeout(CONNECT_TIMEOUT, connect)
        .await
        .context("live update socket timed out")??;
    socket
        .send(text(
            json!({ "MessageType": "SessionsStart", "Data": "0,1000" }),
        ))
        .await?;
    tracing::info!("listening for live Jellyfin updates");

    // Whatever happened while disconnected was not announced to us.
    if live.connected_before {
        live.request_full_sync(state);
    }
    live.connected_before = true;

    let mut ping_every = KEEPALIVE;
    let mut silence_limit = SILENCE_LIMIT;
    let mut next_ping = Instant::now() + ping_every;
    let mut last_heard = Instant::now();
    loop {
        tokio::select! {
            frame = socket.next() => {
                last_heard = Instant::now();
                match frame.context("Jellyfin closed the socket")?? {
                    Message::Text(raw) => {
                        let Ok(msg) = serde_json::from_str::<Value>(&raw) else {
                            continue;
                        };
                        if msg["MessageType"] == "ForceKeepAlive" {
                            if let Some(secs) = msg["Data"].as_u64().filter(|s| *s > 0) {
                                let expiry = Duration::from_secs(secs);
                                ping_every = KEEPALIVE.min(expiry / 3);
                                silence_limit = SILENCE_LIMIT.min(expiry);
                            }
                            next_ping = Instant::now();
                        } else {
                            live.handle(state, jf, &user_id, &msg);
                        }
                    }
                    Message::Close(_) => anyhow::bail!("Jellyfin closed the socket"),
                    _ => {}
                }
            }
            () = tokio::time::sleep_until(next_ping) => {
                socket.send(text(json!({ "MessageType": "KeepAlive" }))).await?;
                next_ping = Instant::now() + ping_every;
            }
            () = tokio::time::sleep_until(last_heard + silence_limit) => {
                anyhow::bail!("live update socket went silent");
            }
            event = events.recv() => {
                if may_change_client(&event) && client_changed(state, Some(jf)).await {
                    return Ok(());
                }
            }
        }
    }
}

fn text(msg: Value) -> Message {
    Message::text(msg.to_string())
}

/// Catalog ids are undashed. Some messages use the dashed form of the same GUID.
fn normalize_id(id: &str) -> String {
    if id.len() == 36 && id.bytes().filter(|b| *b == b'-').count() == 4 {
        id.replace('-', "").to_ascii_lowercase()
    } else {
        id.to_string()
    }
}

fn id_list(data: &Value, key: &str) -> Vec<String> {
    let ids: HashSet<String> = data[key]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(normalize_id)
        .collect();
    ids.into_iter().collect()
}

struct RemotePlay {
    item_id: String,
    position_secs: f64,
    paused: bool,
    moved_at: Instant,
    saved_at: Option<Instant>,
}

/// What the socket has told us so far. Survives reconnects, so a session that ended
/// during an outage is noticed in the next snapshot and not before.
#[derive(Default)]
struct Live {
    connected_before: bool,
    playing: HashMap<String, RemotePlay>,
    sessions: BTreeMap<String, (Option<String>, bool)>,
    refreshes: JoinSet<()>,
    full_sync: JoinSet<()>,
}

impl Live {
    fn handle(&mut self, state: &Arc<AppState>, jf: &JellyfinClient, user_id: &str, msg: &Value) {
        while self.refreshes.try_join_next().is_some() {}
        let data = &msg["Data"];
        let handled = match msg["MessageType"].as_str() {
            Some("Sessions") => self.on_sessions(state, jf, user_id, data),
            Some("UserDataChanged") => on_user_data(state, user_id, data),
            Some("LibraryChanged") => self.on_library(state, data),
            _ => Ok(()),
        };
        if let Err(e) = handled {
            tracing::warn!(error = %e, "live update not applied");
        }
    }

    fn on_sessions(
        &mut self,
        state: &Arc<AppState>,
        jf: &JellyfinClient,
        user_id: &str,
        data: &Value,
    ) -> Result<()> {
        let Some(list) = data.as_array() else {
            return Ok(());
        };
        let now = Instant::now();
        let mut playing = HashMap::new();
        let mut sessions = BTreeMap::new();
        for s in list {
            let Some(session_id) = s["Id"].as_str() else {
                continue;
            };
            let item_id = s["NowPlayingItem"]["Id"].as_str().map(normalize_id);
            let paused = s["PlayState"]["IsPaused"].as_bool().unwrap_or(false);
            sessions.insert(session_id.to_string(), (item_id.clone(), paused));

            // Other people's progress is not ours, and local playback reports its own.
            let is_user = s["UserId"]
                .as_str()
                .is_some_and(|u| normalize_id(u) == normalize_id(user_id));
            let Some(item_id) = item_id else { continue };
            if !is_user || s["DeviceId"].as_str() == Some(jf.device_id()) {
                continue;
            }
            let position_secs = s["PlayState"]["PositionTicks"]
                .as_i64()
                .map_or(0.0, ticks_to_secs);
            let prev = self
                .playing
                .get(session_id)
                .filter(|p| p.item_id == item_id);
            let mut play = RemotePlay {
                item_id,
                position_secs,
                paused,
                moved_at: now,
                saved_at: prev.and_then(|p| p.saved_at),
            };
            if let Some(p) = prev
                && p.position_secs == position_secs
            {
                play.moved_at = p.moved_at;
            }
            if progress_due(prev, &play, now) {
                save_remote_progress(state, &play)?;
                play.saved_at = Some(now);
            }
            playing.insert(session_id.to_string(), play);
        }

        let stopped: HashSet<String> = std::mem::replace(&mut self.playing, playing)
            .into_iter()
            .filter(|(id, old)| {
                self.playing
                    .get(id)
                    .is_none_or(|p| p.item_id != old.item_id)
            })
            .map(|(_, old)| old.item_id)
            .collect();
        if !stopped.is_empty() {
            self.refresh(state, stopped.into_iter().collect(), true);
        }
        if self.sessions != sessions {
            state.emit("sessions.updated", json!({ "sessions": sessions.len() }));
            self.sessions = sessions;
        }
        Ok(())
    }

    fn on_library(&mut self, state: &Arc<AppState>, data: &Value) -> Result<()> {
        let added = id_list(data, "ItemsAdded");
        let updated = id_list(data, "ItemsUpdated");
        let (known, has_new) = {
            let db = state.db.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
            let mut known = Vec::new();
            let mut has_new = false;
            for id in &added {
                if db.get_item(id)?.is_some() {
                    known.push(id.clone());
                } else {
                    has_new = true;
                }
            }
            for id in updated {
                if !added.contains(&id) && db.get_item(&id)?.is_some() {
                    known.push(id);
                }
            }
            (known, has_new)
        };
        // Only a library scan can tell which library a new item belongs to.
        if has_new || known.len() > MAX_TARGETED {
            self.request_full_sync(state);
        } else if !known.is_empty() {
            self.refresh(state, known, false);
        }
        Ok(())
    }

    /// Runs off the socket task, so slow REST calls never delay keepalives.
    fn refresh(&mut self, state: &Arc<AppState>, ids: Vec<String>, settle: bool) {
        let state = state.clone();
        self.refreshes.spawn(async move {
            refresh_items(&state, &ids).await;
            if settle {
                tokio::time::sleep(STOP_SETTLE).await;
                refresh_items(&state, &ids).await;
            }
        });
    }

    fn request_full_sync(&mut self, state: &Arc<AppState>) {
        while self.full_sync.try_join_next().is_some() {}
        if !self.full_sync.is_empty() {
            return;
        }
        let state = state.clone();
        self.full_sync.spawn(async move {
            if let Err(e) = sync_all(state).await {
                tracing::debug!(error = %e, "live repair sync failed");
            }
        });
    }
}

async fn refresh_items(state: &AppState, ids: &[String]) {
    for id in ids {
        if let Err(e) = refresh_item(state, id).await {
            tracing::debug!(item_id = %id, error = %e, "live refresh failed");
        }
    }
}

/// Saves on start, pause, resume and seek, otherwise every [`PROGRESS_EVERY`].
/// Position zero is what players report while loading, so it never replaces a resume point.
fn progress_due(prev: Option<&RemotePlay>, play: &RemotePlay, now: Instant) -> bool {
    if play.position_secs <= 0.0 {
        return false;
    }
    let Some((prev, saved_at)) = prev.and_then(|p| Some((p, p.saved_at?))) else {
        return true;
    };
    if prev.paused != play.paused {
        return true;
    }
    if prev.position_secs == play.position_secs {
        return false;
    }
    let elapsed = now.duration_since(prev.moved_at).as_secs_f64();
    let seeked = (play.position_secs - prev.position_secs - elapsed).abs() > 5.0;
    seeked || now.duration_since(saved_at) >= PROGRESS_EVERY
}

fn save_remote_progress(state: &AppState, play: &RemotePlay) -> Result<()> {
    let item = {
        let db = state.db.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        db.update_local_progress(&play.item_id, play.position_secs, None)?;
        state.invalidate_defaults(&play.item_id);
        db.get_item(&play.item_id)?
    };
    if let Some(item) = item {
        emit_item(state, &item);
    }
    Ok(())
}

fn on_user_data(state: &AppState, user_id: &str, data: &Value) -> Result<()> {
    let is_user = data["UserId"]
        .as_str()
        .is_some_and(|u| normalize_id(u) == normalize_id(user_id));
    if !is_user {
        return Ok(());
    }
    let mut changed = Vec::new();
    {
        let mut db = state.db.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        let pending = pending_ids(&db)?;
        for entry in data["UserDataList"].as_array().into_iter().flatten() {
            let Some(id) = entry["ItemId"].as_str().map(normalize_id) else {
                continue;
            };
            let Some(mut item) = db.get_item(&id)? else {
                continue;
            };
            if let Some(favorite) = entry["IsFavorite"].as_bool() {
                item.is_favorite = favorite;
            }
            // Unsent local progress wins until it has been delivered.
            if !pending.contains(&id) {
                if let Some(ticks) = entry["PlaybackPositionTicks"].as_i64() {
                    item.position_secs = ticks_to_secs(ticks);
                    state.invalidate_defaults(&id);
                }
                if let Some(played) = entry["Played"].as_bool() {
                    item.played = played;
                }
                if let Some(date) = entry["LastPlayedDate"].as_str() {
                    item.last_played_date = Some(date.to_string());
                }
            }
            changed.push(item);
        }
        db.upsert_items_batch(&changed)?;
    }
    for item in &changed {
        emit_item(state, item);
    }
    Ok(())
}

// ---- Artwork ----

/// How long an item without any usable artwork is left alone before asking again.
const MISSING_TTL: Duration = Duration::from_secs(10 * 60);

/// No candidate image exists upstream. Any other error is worth retrying.
#[derive(Debug)]
pub struct ArtworkMissing;

impl std::fmt::Display for ArtworkMissing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("no artwork available")
    }
}

impl std::error::Error for ArtworkMissing {}

struct Candidate {
    item_id: String,
    kind: &'static str,
    tag: Option<String>,
}

/// Backdrop → Thumb → Primary → series Primary, starting at the requested kind.
fn artwork_candidates(
    item_id: &str,
    kind: &'static str,
    item: Option<&MediaItem>,
) -> Vec<Candidate> {
    let own = |kind, tag: Option<&String>| Candidate {
        item_id: item_id.to_string(),
        kind,
        tag: tag.cloned(),
    };
    // Items in a series may carry their parent's backdrop tag, which is wrong for their own id.
    let backdrop_tag = item
        .filter(|it| it.series_id.is_none())
        .and_then(|it| it.backdrop_image_tag.as_ref());
    let thumb_tag = item.and_then(|it| it.thumb_image_tag.as_ref());
    let primary_tag = item.and_then(|it| it.primary_image_tag.as_ref());

    let mut out = Vec::new();
    match kind {
        "Backdrop" => {
            out.push(own("Backdrop", backdrop_tag));
            out.push(own("Thumb", thumb_tag));
        }
        "Thumb" => out.push(own("Thumb", thumb_tag)),
        "Logo" => return vec![own("Logo", None)],
        _ => {}
    }
    out.push(own("Primary", primary_tag));
    if let Some(it) = item
        && let Some(series_id) = it.series_id.as_deref().filter(|s| *s != item_id)
    {
        out.push(Candidate {
            item_id: series_id.to_string(),
            kind: "Primary",
            tag: it.series_primary_image_tag.clone(),
        });
    }
    out
}

/// Ensures an artwork image (`Primary`, `Backdrop`, `Thumb`, `Logo`) is cached on disk at exact
/// pixel dimensions. Concurrent requests for the same file share one download, which finishes
/// even if every requester goes away. Fails with [`ArtworkMissing`] if no candidate exists.
pub async fn ensure_artwork(
    state: &AppState,
    item_id: &str,
    kind: &str,
    max_width: u32,
) -> Result<PathBuf> {
    let item = {
        let db = state.db.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        db.get_item(item_id)?
    };
    artwork_for_item(state, item_id, item.as_ref(), kind, max_width).await
}

pub(crate) async fn artwork_for_item(
    state: &AppState,
    item_id: &str,
    item: Option<&MediaItem>,
    kind: &str,
    max_width: u32,
) -> Result<PathBuf> {
    let safe_id: String = item_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let safe_kind = match kind.to_ascii_lowercase().as_str() {
        "backdrop" => "Backdrop",
        "thumb" => "Thumb",
        "logo" => "Logo",
        _ => "Primary",
    };
    let stem = format!("{safe_id}_{safe_kind}_{max_width}");
    let exact = state.artwork_dir.join(format!("{stem}.jpg"));
    if exact.exists() {
        return Ok(exact);
    }

    let candidates = artwork_candidates(item_id, safe_kind, item);
    // Substitutes are filed under the current tags, so better art replaces them once it exists.
    let mut tags = DefaultHasher::new();
    for c in &candidates {
        c.tag.hash(&mut tags);
    }
    let fallback = state
        .artwork_dir
        .join(format!("{stem}_alt{:016x}.jpg", tags.finish()));
    let missing = fallback.with_extension("missing");
    let cached = || -> Option<Result<PathBuf>> {
        if let Some(hit) = [&exact, &fallback].into_iter().find(|p| p.exists()) {
            return Some(Ok(hit.clone()));
        }
        recently_marked(&missing).then(|| Err(ArtworkMissing.into()))
    };
    if let Some(hit) = cached() {
        return hit;
    }

    let flight = {
        let mut locks = state
            .artwork_locks
            .lock()
            .map_err(|_| anyhow::anyhow!("artwork lock"))?;
        match locks.get(&exact).and_then(std::sync::Weak::upgrade) {
            Some(flight) => flight,
            None => {
                locks.retain(|_, flight| flight.strong_count() > 0);
                let flight = Arc::new(tokio::sync::Mutex::new(()));
                locks.insert(exact.clone(), Arc::downgrade(&flight));
                flight
            }
        }
    };
    let guard = match flight.clone().try_lock_owned() {
        Ok(guard) => guard,
        Err(_) => {
            // Share the outcome of the running download, including failure.
            let _done = flight.lock().await;
            return cached().unwrap_or_else(|| Err(anyhow::anyhow!("artwork download failed")));
        }
    };
    if let Some(hit) = cached() {
        return hit;
    }

    let jf = state
        .jellyfin
        .read()
        .await
        .clone()
        .context("Jellyfin client not initialized")?;
    tokio::spawn(async move {
        let _guard = guard;
        download_artwork(&jf, &candidates, max_width, exact, fallback, &missing).await
    })
    .await
    .context("artwork download stopped")?
}

fn recently_marked(marker: &Path) -> bool {
    std::fs::metadata(marker)
        .and_then(|m| m.modified())
        .is_ok_and(|at| at.elapsed().is_ok_and(|age| age < MISSING_TTL))
}

async fn download_artwork(
    jf: &JellyfinClient,
    candidates: &[Candidate],
    max_width: u32,
    exact: PathBuf,
    fallback: PathBuf,
    missing: &Path,
) -> Result<PathBuf> {
    for (idx, c) in candidates.iter().enumerate() {
        let bytes = match jf
            .download_image_bytes(&c.item_id, c.kind, max_width, None, c.tag.as_deref())
            .await
        {
            Ok(bytes) => bytes,
            // Only a missing image justifies a substitute. Outages and auth errors do not.
            Err(e) if is_not_found(&e) => continue,
            Err(e) => return Err(e),
        };
        anyhow::ensure!(!bytes.is_empty(), "Jellyfin returned an empty image");
        let path = if idx == 0 { exact } else { fallback };
        let tmp = path.with_extension("jpg.tmp");
        tokio::fs::write(&tmp, &bytes).await?;
        tokio::fs::rename(&tmp, &path).await?;
        return Ok(path);
    }
    tokio::fs::write(missing, b"").await?;
    Err(ArtworkMissing.into())
}

fn is_not_found(err: &anyhow::Error) -> bool {
    err.downcast_ref::<reqwest::Error>()
        .and_then(reqwest::Error::status)
        == Some(StatusCode::NOT_FOUND)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn play(position_secs: f64, paused: bool, at: Instant, saved: Option<Instant>) -> RemotePlay {
        RemotePlay {
            item_id: "i".into(),
            position_secs,
            paused,
            moved_at: at,
            saved_at: saved,
        }
    }

    #[test]
    fn remote_progress_is_saved_on_transitions_and_throttled_otherwise() {
        let t0 = Instant::now();
        let t2 = t0 + Duration::from_secs(2);
        let t11 = t0 + Duration::from_secs(11);
        let prev = play(100.0, false, t0, Some(t0));
        let due = |next: RemotePlay, now| progress_due(Some(&prev), &next, now);

        assert!(!progress_due(None, &play(0.0, false, t0, None), t0));
        assert!(progress_due(None, &play(5.0, false, t0, None), t0));
        assert!(!due(play(102.0, false, t2, Some(t0)), t2));
        assert!(due(play(111.0, false, t11, Some(t0)), t11));
        assert!(!due(play(100.0, false, t0, Some(t0)), t11));
        assert!(due(play(100.0, true, t0, Some(t0)), t2));
        assert!(due(play(40.0, false, t2, Some(t0)), t2));
    }

    #[test]
    fn socket_url_keeps_the_base_path_and_hides_the_token() {
        let jf = JellyfinClient::new("https://host/jelly/", "s3cret").unwrap();
        let request = socket_request(&jf).unwrap().into_client_request().unwrap();
        assert_eq!(request.uri().to_string(), "wss://host/jelly/socket");
        let auth = &request.headers()[reqwest::header::AUTHORIZATION];
        assert!(auth.to_str().unwrap().contains("s3cret"));
        assert!(auth.is_sensitive());
    }

    /// rustls panics on first use unless exactly one crypto provider is compiled in.
    #[tokio::test]
    async fn tls_is_available_and_never_downgraded() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("https://{}", listener.local_addr().unwrap());
        let jf = JellyfinClient::new(url, "s3cret").unwrap();
        let connect = tokio_tungstenite::connect_async(socket_request(&jf).unwrap());
        let server = async {
            let (mut tcp, _) = listener.accept().await.unwrap();
            let mut first = [0u8; 1];
            tokio::io::AsyncReadExt::read_exact(&mut tcp, &mut first)
                .await
                .unwrap();
            first[0]
        };
        let (result, first) = tokio::join!(connect, server);
        assert!(result.is_err());
        assert_eq!(first, 0x16, "expected a TLS handshake record");
    }

    #[test]
    fn only_dashed_guids_are_rewritten() {
        assert_eq!(
            normalize_id("7E5DE360-0000-1111-2222-333344445555"),
            "7e5de360000011112222333344445555"
        );
        assert_eq!(normalize_id("ep-eva-1"), "ep-eva-1");
    }

    #[test]
    fn pending_staleness_compares_last_played_at_millisecond_precision() {
        let updated = "2026-01-01T00:00:00.123456789Z";
        let server = |played, date: Option<&str>| MediaItem {
            played,
            last_played_date: date.map(str::to_string),
            ..Default::default()
        };
        assert!(pending_stale(None, updated, &server(true, None)));
        assert!(!pending_stale(Some(false), updated, &server(true, None)));
        // Same millisecond is not strictly newer.
        assert!(!pending_stale(
            None,
            updated,
            &server(false, Some("2026-01-01T00:00:00.123999Z"))
        ));
        assert!(pending_stale(
            None,
            updated,
            &server(false, Some("2026-01-01T00:00:00.124Z"))
        ));
    }

    #[tokio::test]
    async fn flush_checks_each_live_item_and_only_pushes_newer_offline_changes() {
        use axum::{Json, extract::Request, http::StatusCode, response::IntoResponse};
        let dir = std::env::temp_dir().join(format!("rf-sync-{}", uuid::Uuid::new_v4()));
        let db = crate::db::Db::open_in_memory().unwrap();
        for (id, played) in [
            ("finished", None),
            ("newer", None),
            ("offline", None),
            ("unwatch", Some(false)),
            ("rewatch", Some(true)),
            ("unavailable", None),
        ] {
            db.queue_pending_progress(id, 420.0, played).unwrap();
        }
        let state = AppState::isolated(Default::default(), db, dir.clone());
        let writes = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = writes.clone();
        let router = axum::Router::new().fallback(move |req: Request| {
            let log = log.clone();
            async move {
                if let Some(id) = req.uri().path().strip_prefix("/Users/me/Items/") {
                    if id == "unavailable" {
                        return StatusCode::SERVICE_UNAVAILABLE.into_response();
                    }
                    let newer = matches!(id, "newer" | "rewatch");
                    return Json(json!({"Id": id, "UserData": {
                        "Played": matches!(id, "finished" | "unwatch"),
                        "LastPlayedDate": if newer { "2099-01-01T00:00:00Z" } else { "2000-01-01T00:00:00Z" }
                    }})).into_response();
                }
                let action = format!("{} {}", req.method(), req.uri().path());
                let bytes = axum::body::to_bytes(req.into_body(), 4096).await.unwrap();
                let body = serde_json::from_slice::<Value>(&bytes).unwrap_or_default();
                log.lock().unwrap().push((action,body));
                StatusCode::NO_CONTENT.into_response()
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let jf = JellyfinClient::new(
            format!("http://{}", listener.local_addr().unwrap()),
            "token",
        )
        .unwrap();
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        flush_pending(&state, &jf, "me").await.unwrap();
        task.abort();
        let pending = state.db.lock().unwrap().take_pending_progress().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].item_id, "unavailable");
        let mut writes = writes.lock().unwrap();
        writes.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(writes.len(), 2, "{writes:?}");
        assert_eq!(writes[0].0, "DELETE /Users/me/PlayedItems/unwatch");
        assert_eq!(writes[1].0, "POST /Sessions/Playing/Stopped");
        assert_eq!(writes[1].1["ItemId"], "offline");
        assert_eq!(writes[1].1["PositionTicks"], 4_200_000_000_u64);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
