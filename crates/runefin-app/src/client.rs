//! Background HTTP + SSE bridge between `runefin-app` and `runefind`.
//! All network, SQLite, artwork fetch, and Seerr/Admin API calls run off the UI thread.

use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use futures_util::StreamExt;
use rune::{Image, ImageCache, Waker};
use serde_json::{Value, json};

use runefin_core::config::Config;
use runefin_core::models::{
    AdminOverview, AudioDeviceInfo, ClipExportRequest, ClipExportResult, DownloadJob,
    ExternalSubtitle, HomePayload, ItemDetailPayload, MediaItem, MediaSegment, PersonPayload,
    PlaybackSnapshot, QueueEntry, RemoteSearchResult, RemoteSession, SeerrSearchResult,
    SyncPlayGroup, TrackDecision,
};

/// ffmpeg, Zipline uploads, full syncs and MyAnimeList runs outlast the default timeout.
const SLOW: Duration = Duration::from_secs(600);

#[allow(dead_code)]
#[derive(Debug)]
pub enum DaemonReq {
    FetchHome,
    TriggerSync,
    FetchLibrary {
        library_id: String,
        unwatched: bool,
        sort: String,
        filter: String,
    },
    FetchDetail(String),
    FetchPerson(String),
    FetchStudio(String),
    Search {
        query: String,
        seerr: bool,
    },
    Prewarm(String),
    DecideTracksAndPlay {
        item_id: String,
        start_secs: Option<f64>,
        audio_override: Option<i32>,
        sub_override: Option<i32>,
        /// Echoed in `ReadyToPlay`, so a reply overtaken by a newer play, stop or navigation can
        /// be dropped.
        play_gen: u64,
    },
    SaveTrackOverride {
        item_id: String,
        audio_index: Option<i32>,
        subtitle_index: Option<i32>,
        secondary_subtitle_index: Option<i32>,
        series_wide: bool,
    },
    SaveSubDelay {
        item_id: String,
        delay_secs: f64,
    },
    SaveLibrarySpeed {
        library_key: String,
        speed: f64,
    },
    ReportProgress {
        item_id: String,
        position_secs: f64,
        duration_secs: f64,
        paused: bool,
        stopped: bool,
        audio_index: Option<i32>,
        subtitle_index: Option<i32>,
    },
    PushPlaybackState(PlaybackSnapshot),
    PushAudioDevices(Vec<AudioDeviceInfo>),
    SetPlayed {
        item_id: String,
        played: bool,
    },
    QueueAdd(String),
    QueueRemove(i64),
    QueueClear,
    QueuePopAndPlay,
    FetchQueue,
    DownloadAdd(String),
    DownloadSeason {
        series_id: String,
        season_number: i32,
    },
    DownloadRemove(String),
    FetchDownloads,
    FetchArtwork {
        cache_key: String,
        item_id: String,
        kind: String,
        width: u32,
    },
    ExportClip(ClipExportRequest),
    SeerrRequest {
        media_type: String,
        tmdb_id: i64,
    },
    FetchSyncPlay,
    SyncPlayCreate(String),
    SyncPlayJoin(String),
    SyncPlayLeave,
    RoomFilter {
        other_users: Vec<String>,
        max_runtime_mins: Option<f64>,
        exclude_anime: bool,
        movies_only: bool,
    },
    /// Queues a subtitle search for a movie or episode.
    BazarrSearch(String),
    /// `dry_run` previews and never writes to MyAnimeList. `apply` alone writes. Neither only
    /// refreshes the local review.
    MalSync {
        apply: bool,
        dry_run: bool,
    },
    SaveConfig(Config),
    // Admin
    FetchAdminOverview,
    /// Sessions alone, without the rest of the admin overview.
    FetchSessions,
    AdminScan,
    AdminTaskRun(String),
    AdminTaskStop(String),
    AdminUserCreate {
        name: String,
        password: String,
    },
    AdminUserDelete(String),
    AdminUserPolicy {
        user_id: String,
        is_admin: Option<bool>,
        is_disabled: Option<bool>,
        enable_video_transcoding: Option<bool>,
    },
    AdminUserPasswordReset {
        user_id: String,
        password: String,
    },
    AdminSessionStop(String),
    AdminSessionMessage {
        session_id: String,
        text: String,
    },
    AdminApiKeyCreate(String),
    AdminApiKeyRevoke(String),
    AdminLogRead(String),
    AdminIdentifySearch {
        item_type: String,
        name: String,
        year: Option<i32>,
    },
    AdminIdentifyApply {
        item_id: String,
        result: RemoteSearchResult,
    },
    AdminItemRefresh(String),
}

#[allow(dead_code, clippy::large_enum_variant)]
#[derive(Debug)]
pub enum DaemonResp {
    Home(HomePayload),
    LibraryItems {
        library_id: String,
        items: Vec<MediaItem>,
    },
    Detail(ItemDetailPayload),
    Person(PersonPayload),
    Studio(PersonPayload),
    SearchResults {
        query: String,
        local: Vec<MediaItem>,
        seerr: Vec<SeerrSearchResult>,
    },
    ReadyToPlay {
        item: MediaItem,
        decision: TrackDecision,
        segments: Vec<MediaSegment>,
        start_secs: f64,
        sub_delay_secs: f64,
        speed: f64,
        stream_url: String,
        /// Sidecars of `item.streams`, served by the daemon proxy.
        external_subtitles: Vec<ExternalSubtitle>,
        /// What follows `item` in its series. Always `None` for anything but an episode.
        next_episode: Option<MediaItem>,
        play_gen: u64,
    },
    PlayFailed {
        play_gen: u64,
        reason: String,
    },
    ArtworkFailed(String),
    Queue(Vec<QueueEntry>),
    Downloads(Vec<DownloadJob>),
    ArtworkLoaded {
        cache_key: String,
        image: Image,
        ambient_tint: Option<rune::Color>,
    },
    ClipExported(ClipExportResult),
    SyncPlayGroups(Vec<SyncPlayGroup>),
    SyncPlayFailed(String),
    RoomFilterResults(Vec<MediaItem>),
    AdminOverview(AdminOverview),
    /// Answers `FetchSessions`, and arrives unasked when a session starts, stops or pauses.
    Sessions(Vec<RemoteSession>),
    /// Watch state, favourite or metadata of this item id changed.
    ItemUpdated(String),
    AdminLogContent {
        name: String,
        content: String,
    },
    AdminIdentifyResults(Vec<RemoteSearchResult>),
    RemoteCommand(Value),
    Toast {
        title: String,
        body: Option<String>,
        is_error: bool,
    },
}

#[allow(dead_code)]
pub struct DaemonBridge {
    pub tx: Sender<DaemonReq>,
    pub rx: Receiver<DaemonResp>,
    pub base_url: String,
}

impl DaemonBridge {
    pub fn spawn(base_url: String, waker: Waker, images: Arc<ImageCache>) -> Self {
        let (req_tx, req_rx) = mpsc::channel::<DaemonReq>();
        let (resp_tx, resp_rx) = mpsc::channel::<DaemonResp>();
        let base = base_url.trim_end_matches('/').to_string();
        let base_ret = base.clone();

        std::thread::Builder::new()
            .name("runefin-daemon-bridge".into())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                    .expect("tokio runtime");
                rt.block_on(async move {
                    let http = reqwest::Client::builder()
                        .connect_timeout(Duration::from_secs(3))
                        .timeout(Duration::from_secs(45))
                        .pool_max_idle_per_host(8)
                        .build()
                        .expect("reqwest client");

                    // Spawn SSE listener so CLI / Kestrel commands & sync updates push straight into UI!
                    {
                        let sse_base = base.clone();
                        let sse_tx = resp_tx.clone();
                        let sse_wake = waker.clone();
                        tokio::spawn(async move {
                            sse_loop(sse_base, sse_tx, sse_wake).await;
                        });
                    }

                    // Process requests concurrently via tokio tasks.
                    while let Ok(req) = req_rx.recv() {
                        let http = http.clone();
                        let base = base.clone();
                        let tx = resp_tx.clone();
                        let wake = waker.clone();
                        let imgs = images.clone();
                        tokio::spawn(async move {
                            handle_req(req, &http, &base, &tx, &wake, &imgs).await;
                        });
                    }
                });
            })
            .expect("spawn daemon bridge");

        Self {
            tx: req_tx,
            rx: resp_rx,
            base_url: base_ret,
        }
    }

    pub fn send(&self, req: DaemonReq) {
        let _ = self.tx.send(req);
    }
}

async fn sse_loop(base: String, tx: Sender<DaemonResp>, waker: Waker) {
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(3))
        .build()
        .unwrap_or_default();

    // Fetch sessions beside the stream so a slow Jellyfin cannot delay playback commands.
    // `Notify` holds one permit, so a burst of changes costs a single extra fetch.
    let sessions_changed = Arc::new(tokio::sync::Notify::new());
    {
        let (base, tx, waker) = (base.clone(), tx.clone(), waker.clone());
        let (client, changed) = (client.clone(), sessions_changed.clone());
        tokio::spawn(async move {
            loop {
                changed.notified().await;
                let req = client
                    .get(format!("{base}/sessions"))
                    .timeout(Duration::from_secs(15));
                if let Ok(list) = fetch::<Vec<RemoteSession>>(req).await {
                    let _ = tx.send(DaemonResp::Sessions(list));
                    waker();
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        });
    }

    loop {
        // `client=ui` is how the daemon knows a desktop app is there to act on commands.
        if let Ok(resp) = client.get(format!("{base}/events?client=ui")).send().await
            && resp.status().is_success()
        {
            let mut stream = resp.bytes_stream();
            // Bytes, because a chunk can end inside a character.
            let mut buf = Vec::new();
            while let Some(Ok(chunk)) = stream.next().await {
                buf.extend_from_slice(&chunk);
                while let Some(pos) = buf.windows(2).position(|w| w == b"\n\n") {
                    let block: Vec<u8> = buf.drain(..pos + 2).collect();
                    match parse_event(&String::from_utf8_lossy(&block)) {
                        Some(UiEvent::Send(msg)) => {
                            let _ = tx.send(msg);
                            waker();
                        }
                        Some(UiEvent::SessionsChanged) => sessions_changed.notify_one(),
                        None => {}
                    }
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

#[allow(clippy::large_enum_variant)]
enum UiEvent {
    Send(DaemonResp),
    /// The event only carries a count, so the list has to be fetched.
    SessionsChanged,
}

fn parse_event(block: &str) -> Option<UiEvent> {
    let mut name = "";
    let mut data = String::new();
    for line in block.lines() {
        if let Some(e) = line.strip_prefix("event:") {
            name = e.trim();
        } else if let Some(d) = line.strip_prefix("data:") {
            data.push_str(d.trim());
        }
    }
    let mut event: Value = serde_json::from_str(&data).ok()?;
    let payload = match event.get_mut("payload") {
        Some(p) => p.take(),
        None => event,
    };
    let refresh = |cmd: &str| DaemonResp::RemoteCommand(json!({ "cmd": cmd }));
    Some(UiEvent::Send(match name {
        // Every command goes to the app as sent, `screenshot` included.
        "playback.command" => DaemonResp::RemoteCommand(payload),
        "item.updated" => DaemonResp::ItemUpdated(payload["item_id"].as_str()?.to_string()),
        "sessions.updated" => return Some(UiEvent::SessionsChanged),
        "sync.updated" => refresh("refresh_home"),
        "download.progress" | "download.removed" => refresh("refresh_downloads"),
        "queue.updated" => refresh("refresh_queue"),
        _ => return None,
    }))
}

/// Sends a request, turning every failure into a line fit for a toast.
async fn call(req: reqwest::RequestBuilder) -> Result<reqwest::Response, String> {
    let resp = req.send().await.map_err(|e| {
        if e.is_timeout() {
            "runefind took too long to answer".to_string()
        } else if e.is_connect() {
            "runefind is not running".to_string()
        } else {
            e.without_url().to_string()
        }
    })?;
    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }
    let body = resp.text().await.unwrap_or_default();
    Err(error_text(&body).unwrap_or_else(|| format!("runefind answered {status}")))
}

/// The daemon answers `{"error": …}`; axum rejects malformed bodies in plain text.
fn error_text(body: &str) -> Option<String> {
    let text = match serde_json::from_str::<Value>(body) {
        Ok(v) => v["error"].as_str()?.trim().to_string(),
        Err(_) => body.lines().next()?.trim().to_string(),
    };
    (!text.is_empty()).then(|| text.chars().take(240).collect())
}

async fn fetch<T: serde::de::DeserializeOwned>(req: reqwest::RequestBuilder) -> Result<T, String> {
    call(req)
        .await?
        .json()
        .await
        .map_err(|e| e.without_url().to_string())
}

fn done(title: impl Into<String>, body: Option<String>) -> DaemonResp {
    DaemonResp::Toast {
        title: title.into(),
        body,
        is_error: false,
    }
}

fn failed(title: impl Into<String>, why: String) -> DaemonResp {
    DaemonResp::Toast {
        title: title.into(),
        body: Some(why),
        is_error: true,
    }
}

/// The toast for an action whose reply carries nothing worth showing.
async fn act(req: reqwest::RequestBuilder, ok: impl Into<String>, fail: &str) -> DaemonResp {
    match call(req).await {
        Ok(_) => done(ok, None),
        Err(e) => failed(fail, e),
    }
}

/// Every sidecar goes through the daemon, which holds the credentials.
fn external_subtitles(base: &str, item: &MediaItem) -> Vec<ExternalSubtitle> {
    let id = urlencoding::encode(&item.id);
    item.streams
        .iter()
        .filter(|s| s.is_external && s.stream_type == "Subtitle")
        .map(|s| ExternalSubtitle {
            jf_index: s.index,
            url: format!("{base}/proxy/subtitle/{id}/{}", s.index),
            title: s
                .title
                .clone()
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| s.display_title.clone()),
            language: s.language.clone(),
            codec: s.codec.clone(),
            is_default: s.is_default,
            is_forced: s.is_forced,
        })
        .collect()
}

/// The episode after `playing` in series order. Skips other copies of the same episode, and
/// specials do not lead into season one.
fn following_episode(playing: &MediaItem, episodes: &[MediaItem]) -> Option<MediaItem> {
    if playing.item_type != "Episode" {
        return None;
    }
    let code = |e: &MediaItem| e.season_number.zip(e.episode_number);
    let special = |e: &MediaItem| e.season_number == Some(0);
    let at = episodes.iter().position(|e| e.id == playing.id)?;
    episodes[at + 1..]
        .iter()
        .find(|e| code(e).is_none() || code(e) != code(playing))
        .filter(|e| special(e) == special(playing))
        .cloned()
}

/// In the daemon, `apply: false` always fetches, so a preview has to be `apply` plus `dry_run`.
fn mal_body(apply: bool, dry_run: bool) -> Value {
    json!({ "apply": apply || dry_run, "dry_run": dry_run })
}

fn season_toast(season: i32, reply: &Value) -> DaemonResp {
    let count = |key: &str| reply[key].as_array().map_or(0, Vec::len);
    let (queued, skipped, broken) = (count("queued"), count("skipped"), count("failed"));
    let name = if season == 0 {
        "specials".to_string()
    } else {
        format!("season {season}")
    };
    if broken > 0 {
        return failed(
            format!("{name}: {broken} downloads could not start"),
            format!("{queued} queued, {skipped} already here or in progress"),
        );
    }
    if queued == 0 {
        return done(format!("{name} is already downloaded or in progress"), None);
    }
    done(
        format!("downloading {name}"),
        Some(format!(
            "{queued} queued, {skipped} already here or in progress"
        )),
    )
}

async fn handle_req(
    req: DaemonReq,
    http: &reqwest::Client,
    base: &str,
    tx: &Sender<DaemonResp>,
    waker: &Waker,
    images: &Arc<ImageCache>,
) {
    let send = |msg: DaemonResp| {
        let _ = tx.send(msg);
        waker();
    };
    let send_overview = || async {
        if let Ok(ov) = fetch(http.get(format!("{base}/admin/overview"))).await {
            send(DaemonResp::AdminOverview(ov));
        }
    };

    match req {
        DaemonReq::FetchHome => {
            if let Ok(resp) = http.get(format!("{base}/home")).send().await
                && let Ok(home) = resp.json::<HomePayload>().await
            {
                send(DaemonResp::Home(home));
            }
        }
        DaemonReq::TriggerSync => {
            match http.post(format!("{base}/sync")).timeout(SLOW).send().await {
                Ok(r) if r.status().is_success() => {
                    let v: Value = r.json().await.unwrap_or_default();
                    let n = v["synced_items"].as_u64().unwrap_or(0);
                    send(DaemonResp::Toast {
                        title: format!("synced {n} items from tetrapod"),
                        body: None,
                        is_error: false,
                    });
                    if let Ok(hr) = http.get(format!("{base}/home")).send().await
                        && let Ok(home) = hr.json::<HomePayload>().await
                    {
                        send(DaemonResp::Home(home));
                    }
                }
                Ok(r) => send(DaemonResp::Toast {
                    title: format!("sync failed ({})", r.status()),
                    body: None,
                    is_error: true,
                }),
                Err(e) => send(DaemonResp::Toast {
                    title: "could not reach runefind".into(),
                    body: Some(e.to_string()),
                    is_error: true,
                }),
            }
        }
        DaemonReq::FetchLibrary {
            library_id,
            unwatched,
            sort,
            filter,
        } => {
            let url = format!(
                "{base}/libraries/{}/items?unwatched={unwatched}&sort={}&q={}",
                urlencoding::encode(&library_id),
                urlencoding::encode(&sort),
                urlencoding::encode(&filter)
            );
            if let Ok(resp) = http.get(&url).send().await
                && let Ok(items) = resp.json::<Vec<MediaItem>>().await
            {
                send(DaemonResp::LibraryItems { library_id, items });
            }
        }
        DaemonReq::FetchDetail(id) => {
            let url = format!("{base}/items/{}", urlencoding::encode(&id));
            if let Ok(resp) = http.get(&url).send().await
                && let Ok(detail) = resp.json::<ItemDetailPayload>().await
            {
                send(DaemonResp::Detail(detail));
            }
        }
        DaemonReq::FetchPerson(name) => {
            let url = format!("{base}/people/{}", urlencoding::encode(&name));
            if let Ok(resp) = http.get(&url).send().await
                && let Ok(p) = resp.json::<PersonPayload>().await
            {
                send(DaemonResp::Person(p));
            }
        }
        DaemonReq::FetchStudio(name) => {
            let url = format!("{base}/studios/{}", urlencoding::encode(&name));
            if let Ok(resp) = http.get(&url).send().await
                && let Ok(p) = resp.json::<PersonPayload>().await
            {
                send(DaemonResp::Studio(p));
            }
        }
        DaemonReq::Search { query, seerr } => {
            // Publish FTS hits before waiting for Seerr. Preserve their order when
            // the second batch arrives so the highlighted item stays put.
            let q = urlencoding::encode(&query);
            let url = format!("{base}/search?q={q}&limit=30&seerr=false");
            let remote = format!("{base}/seerr/search?q={q}");
            let local: Vec<MediaItem> = fetch::<Value>(http.get(url))
                .await
                .ok()
                .and_then(|mut v| serde_json::from_value(v["local"].take()).ok())
                .unwrap_or_default();
            send(DaemonResp::SearchResults {
                query: query.clone(),
                local: local.clone(),
                seerr: Vec::new(),
            });
            if seerr && let Ok(seerr) = fetch(http.get(remote)).await {
                send(DaemonResp::SearchResults {
                    query,
                    local,
                    seerr,
                });
            }
        }
        DaemonReq::Prewarm(id) => {
            let _ = http
                .post(format!("{base}/items/{}/prewarm", urlencoding::encode(&id)))
                .send()
                .await;
        }
        DaemonReq::DecideTracksAndPlay {
            item_id,
            start_secs,
            audio_override,
            sub_override,
            play_gen,
        } => {
            let det_url = format!("{base}/items/{}", urlencoding::encode(&item_id));
            let detail: ItemDetailPayload = match fetch(http.get(&det_url)).await {
                Ok(detail) => detail,
                Err(reason) => return send(DaemonResp::PlayFailed { play_gen, reason }),
            };
            // If user clicked Play on a Series, jump directly to its next episode!
            let play_item = if detail.item.item_type == "Series" {
                match detail.next_episode {
                    Some(episode) => episode,
                    None => {
                        return send(DaemonResp::PlayFailed {
                            play_gen,
                            reason: "no episodes yet".into(),
                        });
                    }
                }
            } else {
                detail.item
            };
            let next_episode = following_episode(&play_item, &detail.episodes);
            let pid = play_item.id.clone();

            let (dec_r, seg_r, delay_r, speed_r) = tokio::join!(
                fetch::<TrackDecision>(http.get(format!(
                    "{base}/tracks/{}/decide",
                    urlencoding::encode(&pid)
                ))),
                http.get(format!(
                    "{base}/items/{}/segments",
                    urlencoding::encode(&pid)
                ))
                .send(),
                http.get(format!(
                    "{base}/prefs/sub-delay/{}",
                    urlencoding::encode(&pid)
                ))
                .send(),
                http.get(format!(
                    "{base}/prefs/speed/{}",
                    urlencoding::encode(if play_item.is_youtube {
                        "youtube"
                    } else {
                        "cinema"
                    })
                ))
                .send(),
            );

            // An empty decision would mean "subtitles off", so rank the tracks locally instead.
            let mut decision = match dec_r {
                Ok(decision) => decision,
                Err(_) => runefin_core::decider::decide_tracks(&play_item, None, None).await,
            };
            if let Some(a) = audio_override {
                decision.audio_index = (a >= 0).then_some(a);
            }
            if let Some(s) = sub_override {
                decision.subtitle_index = if s < 0 { None } else { Some(s) };
            }

            let segments: Vec<MediaSegment> = match seg_r {
                Ok(r) => r.json().await.unwrap_or_default(),
                Err(_) => play_item.segments.clone(),
            };
            let sub_delay_secs = match delay_r {
                Ok(r) => r
                    .json::<Value>()
                    .await
                    .ok()
                    .and_then(|v| v["delay_secs"].as_f64())
                    .unwrap_or(0.0),
                Err(_) => 0.0,
            };
            let speed = match speed_r {
                Ok(r) => r
                    .json::<Value>()
                    .await
                    .ok()
                    .and_then(|v| v["speed"].as_f64())
                    .unwrap_or(1.0),
                Err(_) => 1.0,
            };

            let resume_pos = start_secs.unwrap_or({
                if play_item.position_secs > 10.0 && !play_item.played {
                    play_item.position_secs
                } else {
                    0.0
                }
            });
            let stream_url = format!("{base}/proxy/stream/{}", urlencoding::encode(&pid));
            let external_subtitles = external_subtitles(base, &play_item);

            let next_id = next_episode.as_ref().map(|e| e.id.clone());
            send(DaemonResp::ReadyToPlay {
                item: play_item,
                decision,
                segments,
                start_secs: resume_pos,
                sub_delay_secs,
                speed,
                stream_url,
                external_subtitles,
                next_episode,
                play_gen,
            });

            if let Some(id) = next_id {
                let _ = http
                    .post(format!("{base}/items/{}/prewarm", urlencoding::encode(&id)))
                    .send()
                    .await;
            }
        }
        DaemonReq::SaveTrackOverride {
            item_id,
            audio_index,
            subtitle_index,
            secondary_subtitle_index,
            series_wide,
        } => {
            let req = http
                .post(format!(
                    "{base}/tracks/{}/override",
                    urlencoding::encode(&item_id)
                ))
                .json(&json!({
                    "audio_index": audio_index,
                    "subtitle_index": subtitle_index,
                    "secondary_subtitle_index": secondary_subtitle_index,
                    "series_wide": series_wide,
                }));
            if let Err(e) = call(req).await {
                send(failed("track choice not saved", e));
            }
        }
        DaemonReq::SaveSubDelay {
            item_id,
            delay_secs,
        } => {
            let _ = http
                .post(format!(
                    "{base}/prefs/sub-delay/{}",
                    urlencoding::encode(&item_id)
                ))
                .json(&json!({ "value": delay_secs }))
                .send()
                .await;
        }
        DaemonReq::SaveLibrarySpeed { library_key, speed } => {
            let _ = http
                .post(format!(
                    "{base}/prefs/speed/{}",
                    urlencoding::encode(&library_key)
                ))
                .json(&json!({ "value": speed }))
                .send()
                .await;
        }
        DaemonReq::ReportProgress {
            item_id,
            position_secs,
            duration_secs,
            paused,
            stopped,
            audio_index,
            subtitle_index,
        } => {
            let _ = http
                .post(format!("{base}/playback/progress"))
                .json(&json!({
                    "item_id": item_id,
                    "position_secs": position_secs,
                    "duration_secs": duration_secs,
                    "paused": paused,
                    "stopped": stopped,
                    "audio_index": audio_index,
                    "subtitle_index": subtitle_index,
                }))
                .send()
                .await;
        }
        DaemonReq::PushPlaybackState(snap) => {
            let _ = http
                .post(format!("{base}/playback/state"))
                .json(&snap)
                .send()
                .await;
        }
        DaemonReq::PushAudioDevices(devs) => {
            let _ = http
                .post(format!("{base}/audio-devices"))
                .json(&devs)
                .send()
                .await;
        }
        DaemonReq::SetPlayed { item_id, played } => {
            let req = http
                .post(format!(
                    "{base}/items/{}/played",
                    urlencoding::encode(&item_id)
                ))
                .json(&json!({ "value": played }));
            let (ok, fail) = if played {
                ("marked watched", "could not mark watched")
            } else {
                ("marked unwatched", "could not mark unwatched")
            };
            send(act(req, ok, fail).await);
        }
        DaemonReq::QueueAdd(item_id) => {
            if let Ok(r) = http
                .post(format!("{base}/queue"))
                .json(&json!({ "item_id": item_id }))
                .send()
                .await
                && r.status().is_success()
            {
                send(DaemonResp::Toast {
                    title: "added to tonight's queue".into(),
                    body: None,
                    is_error: false,
                });
            }
            if let Ok(r) = http.get(format!("{base}/queue")).send().await
                && let Ok(q) = r.json::<Vec<QueueEntry>>().await
            {
                send(DaemonResp::Queue(q));
            }
        }
        DaemonReq::QueueRemove(id) => {
            let _ = http.delete(format!("{base}/queue/{id}")).send().await;
            if let Ok(r) = http.get(format!("{base}/queue")).send().await
                && let Ok(q) = r.json::<Vec<QueueEntry>>().await
            {
                send(DaemonResp::Queue(q));
            }
        }
        DaemonReq::QueueClear => {
            let _ = http.post(format!("{base}/queue/clear")).send().await;
            send(DaemonResp::Queue(Vec::new()));
        }
        DaemonReq::QueuePopAndPlay => {
            let _ = http.post(format!("{base}/queue/next")).send().await;
        }
        DaemonReq::FetchQueue => {
            if let Ok(r) = http.get(format!("{base}/queue")).send().await
                && let Ok(q) = r.json::<Vec<QueueEntry>>().await
            {
                send(DaemonResp::Queue(q));
            }
        }
        DaemonReq::DownloadAdd(id) => {
            let req = http.post(format!("{base}/downloads/{}", urlencoding::encode(&id)));
            send(
                act(
                    req,
                    "downloading for offline playback",
                    "offline download failed",
                )
                .await,
            );
            if let Ok(d) = fetch(http.get(format!("{base}/downloads"))).await {
                send(DaemonResp::Downloads(d));
            }
        }
        DaemonReq::DownloadSeason {
            series_id,
            season_number,
        } => {
            let req = http.post(format!(
                "{base}/downloads/season/{}/{season_number}",
                urlencoding::encode(&series_id)
            ));
            send(match fetch::<Value>(req).await {
                Ok(reply) => season_toast(season_number, &reply),
                Err(e) => failed("season download failed", e),
            });
            if let Ok(d) = fetch(http.get(format!("{base}/downloads"))).await {
                send(DaemonResp::Downloads(d));
            }
        }
        DaemonReq::DownloadRemove(id) => {
            let _ = http
                .delete(format!("{base}/downloads/{}", urlencoding::encode(&id)))
                .send()
                .await;
            if let Ok(r) = http.get(format!("{base}/downloads")).send().await
                && let Ok(d) = r.json::<Vec<DownloadJob>>().await
            {
                send(DaemonResp::Downloads(d));
            }
        }
        DaemonReq::FetchDownloads => {
            if let Ok(r) = http.get(format!("{base}/downloads")).send().await
                && let Ok(d) = r.json::<Vec<DownloadJob>>().await
            {
                send(DaemonResp::Downloads(d));
            }
        }
        DaemonReq::FetchArtwork {
            cache_key,
            item_id,
            kind,
            width,
        } => {
            let url = format!(
                "{base}/items/{}/artwork/{}?w={width}",
                urlencoding::encode(&item_id),
                urlencoding::encode(&kind)
            );
            if let Ok(r) = http.get(&url).send().await
                && r.status().is_success()
                && let Ok(bytes) = r.bytes().await
                && !bytes.is_empty()
            {
                let arc: Arc<[u8]> = Arc::from(&bytes[..]);
                let img = images.load(arc);
                img.warm();
                // Wait for the same decode the view uses, off the network workers.
                let sample = img.clone();
                let ambient_tint = tokio::task::spawn_blocking(move || {
                    crate::ambient::extract_image_tint(&sample)
                })
                .await
                .ok()
                .flatten();
                send(DaemonResp::ArtworkLoaded {
                    cache_key,
                    image: img,
                    ambient_tint,
                });
            } else {
                send(DaemonResp::ArtworkFailed(cache_key));
            }
        }
        DaemonReq::ExportClip(clip) => {
            let req = http
                .post(format!("{base}/clips/export"))
                .timeout(SLOW)
                .json(&clip);
            send(match fetch::<ClipExportResult>(req).await {
                Ok(res) => DaemonResp::ClipExported(res),
                Err(e) => failed("clip export failed", e),
            });
        }
        DaemonReq::SeerrRequest {
            media_type,
            tmdb_id,
        } => {
            let req = http
                .post(format!("{base}/seerr/request"))
                .json(&json!({ "media_type": media_type, "tmdb_id": tmdb_id }));
            send(match call(req).await {
                Ok(_) => done("requested via Seerr", Some("sent to Sonarr/Radarr".into())),
                Err(e) => failed("Seerr request failed", e),
            });
        }
        DaemonReq::BazarrSearch(id) => {
            // Bazarr is asked for its own ids first, one slow request at a time.
            let req = http
                .post(format!("{base}/bazarr/search/{}", urlencoding::encode(&id)))
                .timeout(Duration::from_secs(150));
            send(match call(req).await {
                Ok(_) => done(
                    "subtitle search queued",
                    Some("Bazarr adds any match to the library".into()),
                ),
                Err(e) => failed("subtitle search failed", e),
            });
        }
        DaemonReq::FetchSyncPlay => {
            send(match fetch(http.get(format!("{base}/syncplay"))).await {
                Ok(groups) => DaemonResp::SyncPlayGroups(groups),
                Err(error) => DaemonResp::SyncPlayFailed(error),
            });
        }
        DaemonReq::SyncPlayCreate(name) => {
            let req = http
                .post(format!("{base}/syncplay/new"))
                .json(&json!({ "name": name }));
            send(
                act(
                    req,
                    "created SyncPlay room",
                    "could not create SyncPlay room",
                )
                .await,
            );
            if let Ok(g) = fetch(http.get(format!("{base}/syncplay"))).await {
                send(DaemonResp::SyncPlayGroups(g));
            }
        }
        DaemonReq::SyncPlayJoin(gid) => {
            let req = http
                .post(format!("{base}/syncplay/join"))
                .json(&json!({ "group_id": gid }));
            send(act(req, "joined SyncPlay room", "could not join SyncPlay room").await);
        }
        DaemonReq::SyncPlayLeave => {
            let req = http.post(format!("{base}/syncplay/leave"));
            send(act(req, "left SyncPlay room", "could not leave SyncPlay room").await);
        }
        DaemonReq::RoomFilter {
            other_users,
            max_runtime_mins,
            exclude_anime,
            movies_only,
        } => {
            if let Ok(r) = http
                .post(format!("{base}/room-filter"))
                .json(&json!({
                    "other_users": other_users,
                    "max_runtime_mins": max_runtime_mins,
                    "exclude_anime": exclude_anime,
                    "movies_only": movies_only,
                }))
                .send()
                .await
                && let Ok(items) = r.json::<Vec<MediaItem>>().await
            {
                send(DaemonResp::RoomFilterResults(items));
            }
        }
        DaemonReq::MalSync { apply, dry_run } => {
            let writes = apply && !dry_run;
            let req = http
                .post(format!("{base}/mal/sync"))
                .timeout(SLOW)
                .json(&mal_body(apply, dry_run));
            send(match fetch::<Value>(req).await {
                Ok(v) => {
                    let lines: Vec<&str> = v["output"].as_str().unwrap_or("").lines().collect();
                    let tail = lines[lines.len().saturating_sub(2)..].join(" · ");
                    let title = match (writes, dry_run) {
                        (true, _) => "MyAnimeList updated",
                        (_, true) => "MyAnimeList preview, nothing written",
                        _ => "MyAnimeList review refreshed",
                    };
                    done(title, (!tail.is_empty()).then_some(tail))
                }
                Err(e) if writes => failed(
                    "MyAnimeList update did not confirm",
                    format!("{e}. check MyAnimeList before retrying"),
                ),
                Err(e) => failed("mal-sync failed", e),
            });
        }
        DaemonReq::SaveConfig(cfg) => {
            if let Err(e) = call(http.post(format!("{base}/config")).json(&cfg)).await {
                send(failed("settings not saved", e));
            }
        }
        // ---- Admin ----
        DaemonReq::FetchAdminOverview => send_overview().await,
        DaemonReq::FetchSessions => match fetch(http.get(format!("{base}/sessions"))).await {
            Ok(list) => send(DaemonResp::Sessions(list)),
            Err(e) => send(failed("could not load sessions", e)),
        },
        DaemonReq::AdminScan => {
            let req = http.post(format!("{base}/admin/scan"));
            send(act(req, "jellyfin library scan started", "library scan failed").await);
        }
        DaemonReq::AdminTaskRun(id) => {
            let req = http.post(format!(
                "{base}/admin/tasks/{}/run",
                urlencoding::encode(&id)
            ));
            send(
                act(
                    req,
                    "scheduled task started",
                    "could not start scheduled task",
                )
                .await,
            );
            send_overview().await;
        }
        DaemonReq::AdminTaskStop(id) => {
            let req = http.post(format!(
                "{base}/admin/tasks/{}/stop",
                urlencoding::encode(&id)
            ));
            send(
                act(
                    req,
                    "scheduled task stopped",
                    "could not stop scheduled task",
                )
                .await,
            );
            send_overview().await;
        }
        DaemonReq::AdminUserCreate { name, password } => {
            let req = http
                .post(format!("{base}/admin/users"))
                .json(&json!({ "name": name, "password": password }));
            send(
                act(
                    req,
                    format!("created user '{name}'"),
                    "failed to create user",
                )
                .await,
            );
            send_overview().await;
        }
        DaemonReq::AdminUserDelete(id) => {
            let req = http.delete(format!("{base}/admin/users/{}", urlencoding::encode(&id)));
            send(act(req, "user deleted", "failed to delete user").await);
            send_overview().await;
        }
        DaemonReq::AdminUserPolicy {
            user_id,
            is_admin,
            is_disabled,
            enable_video_transcoding,
        } => {
            let req = http
                .post(format!(
                    "{base}/admin/users/{}/policy",
                    urlencoding::encode(&user_id)
                ))
                .json(&json!({
                    "is_admin": is_admin,
                    "is_disabled": is_disabled,
                    "enable_video_transcoding": enable_video_transcoding,
                }));
            send(act(req, "updated user policy", "failed to update user policy").await);
            send_overview().await;
        }
        DaemonReq::AdminUserPasswordReset { user_id, password } => {
            let req = http
                .post(format!(
                    "{base}/admin/users/{}/password",
                    urlencoding::encode(&user_id)
                ))
                .json(&json!({ "password": password }));
            send(match call(req).await {
                Ok(_) => done(
                    "password reset",
                    Some("their devices were signed out".into()),
                ),
                Err(e) => failed("password reset failed", e),
            });
        }
        DaemonReq::AdminSessionStop(session_id) => {
            let req = http
                .post(format!(
                    "{base}/cast/{}/playstate",
                    urlencoding::encode(&session_id)
                ))
                .json(&json!({ "command": "Stop" }));
            send(act(req, "playback stopped", "failed to stop playback").await);
            if let Ok(list) =
                fetch::<Vec<RemoteSession>>(http.get(format!("{base}/sessions"))).await
            {
                send(DaemonResp::Sessions(list));
            }
        }
        DaemonReq::AdminSessionMessage { session_id, text } => {
            let req = http
                .post(format!(
                    "{base}/cast/{}/message",
                    urlencoding::encode(&session_id)
                ))
                .json(&json!({ "header": "Message from the server admin", "text": text }));
            send(act(req, "message sent", "failed to send message").await);
        }
        DaemonReq::AdminApiKeyCreate(app_name) => {
            let req = http
                .post(format!("{base}/admin/api-keys"))
                .json(&json!({ "name": app_name }));
            send(
                act(
                    req,
                    format!("created api key for '{app_name}'"),
                    "failed to create api key",
                )
                .await,
            );
            send_overview().await;
        }
        DaemonReq::AdminApiKeyRevoke(key) => {
            let req = http.delete(format!(
                "{base}/admin/api-keys/{}",
                urlencoding::encode(&key)
            ));
            send(act(req, "api key revoked", "failed to revoke api key").await);
            send_overview().await;
        }
        DaemonReq::AdminLogRead(name) => {
            let url = format!("{base}/admin/logs/{}?tail=180", urlencoding::encode(&name));
            match fetch::<Value>(http.get(&url)).await {
                Ok(v) => send(DaemonResp::AdminLogContent {
                    name,
                    content: v["content"].as_str().unwrap_or("").to_string(),
                }),
                Err(e) => send(failed(format!("could not read log '{name}'"), e)),
            }
        }
        DaemonReq::AdminIdentifySearch {
            item_type,
            name,
            year,
        } => {
            if let Ok(r) = http
                .post(format!("{base}/admin/identify/search"))
                .json(&json!({ "item_type": item_type, "name": name, "year": year }))
                .send()
                .await
                && let Ok(results) = r.json::<Vec<RemoteSearchResult>>().await
            {
                send(DaemonResp::AdminIdentifyResults(results));
            }
        }
        DaemonReq::AdminIdentifyApply { item_id, result } => {
            let req = http
                .post(format!(
                    "{base}/admin/identify/apply/{}",
                    urlencoding::encode(&item_id)
                ))
                .json(&json!({ "result": result, "replace_images": true }));
            send(
                act(
                    req,
                    "metadata updated & images refreshed",
                    "failed to apply metadata match",
                )
                .await,
            );
        }
        DaemonReq::AdminItemRefresh(id) => {
            let req = http.post(format!(
                "{base}/admin/items/{}/refresh",
                urlencoding::encode(&id)
            ));
            send(act(req, "metadata refresh queued", "metadata refresh failed").await);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use runefin_core::models::MediaStream;

    #[tokio::test]
    async fn sessions_use_the_light_endpoint_and_search_publishes_local_hits_first() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (tx, rx) = mpsc::channel();
        let wake: Waker = Arc::new(|| {});
        let images = Arc::new(ImageCache::new(wake.clone()));
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(3))
            .build()
            .unwrap();
        let serve = async {
            let item = MediaItem {
                id: "movie".into(),
                ..Default::default()
            };
            for (path, body) in [
                ("/sessions", json!([])),
                (
                    "/search?q=kung%20fu&limit=30&seerr=false",
                    json!({"local":[item]}),
                ),
                (
                    "/seerr/search?q=kung%20fu",
                    json!([{"id":1,"media_type":"movie","title":"Kung Fu"}]),
                ),
            ] {
                let (socket, _) = listener.accept().await.unwrap();
                let mut reader = BufReader::new(socket);
                let mut line = String::new();
                reader.read_line(&mut line).await.unwrap();
                assert_eq!(line, format!("GET {path} HTTP/1.1\r\n"));
                while line != "\r\n" {
                    line.clear();
                    assert!(reader.read_line(&mut line).await.unwrap() > 0);
                }
                if path.starts_with("/seerr/") {
                    assert!(
                        matches!(rx.try_recv(), Ok(DaemonResp::SearchResults { local, seerr, .. })
                        if local[0].id == "movie" && seerr.is_empty())
                    );
                }
                let response = format!("HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{body}");
                reader
                    .get_mut()
                    .write_all(response.as_bytes())
                    .await
                    .unwrap();
            }
        };
        let run = async {
            handle_req(DaemonReq::FetchSessions, &http, &base, &tx, &wake, &images).await;
            assert!(matches!(rx.try_recv(), Ok(DaemonResp::Sessions(s)) if s.is_empty()));
            let search = DaemonReq::Search {
                query: "kung fu".into(),
                seerr: true,
            };
            handle_req(search, &http, &base, &tx, &wake, &images).await;
            assert!(
                matches!(rx.try_recv(), Ok(DaemonResp::SearchResults { local, seerr, .. })
                if local[0].id == "movie" && seerr[0].id == 1)
            );
        };
        tokio::join!(serve, run);
    }

    fn event(kind: &str, payload: Value) -> Option<UiEvent> {
        let data = json!({ "kind": kind, "payload": payload, "ts_ms": 1 });
        parse_event(&format!("event: {kind}\ndata: {data}\n\n"))
    }

    #[test]
    fn events_reach_the_app() {
        let shot = json!({ "cmd": "screenshot", "with_subs": true, "upload_zipline": false });
        assert!(matches!(
            event("playback.command", shot.clone()),
            Some(UiEvent::Send(DaemonResp::RemoteCommand(cmd))) if cmd == shot
        ));
        assert!(matches!(
            event("item.updated", json!({ "item_id": "ep-1", "played": true })),
            Some(UiEvent::Send(DaemonResp::ItemUpdated(id))) if id == "ep-1"
        ));
        assert!(matches!(
            event("sessions.updated", json!({ "sessions": 2 })),
            Some(UiEvent::SessionsChanged)
        ));
        assert!(event("item.updated", json!({})).is_none());
        assert!(event("playback.state", json!({})).is_none());
        assert!(parse_event(":\n\n").is_none());
    }

    #[test]
    fn every_external_subtitle_goes_through_the_proxy() {
        let stream = |index, kind: &str, is_external| MediaStream {
            index,
            stream_type: kind.into(),
            codec: "ass".into(),
            display_title: "English - ASS".into(),
            is_external,
            ..Default::default()
        };
        let item = MediaItem {
            id: "a/b".into(),
            streams: vec![
                stream(0, "Subtitle", true),
                stream(1, "Video", false),
                stream(2, "Audio", true),
                stream(3, "Subtitle", false),
                stream(7, "Subtitle", true),
            ],
            ..Default::default()
        };
        let subs = external_subtitles("http://127.0.0.1:1", &item);
        let got: Vec<_> = subs.iter().map(|s| (s.jf_index, s.url.as_str())).collect();
        assert_eq!(
            got,
            [
                (0, "http://127.0.0.1:1/proxy/subtitle/a%2Fb/0"),
                (7, "http://127.0.0.1:1/proxy/subtitle/a%2Fb/7"),
            ]
        );
        assert_eq!(subs[0].title, "English - ASS");
    }

    #[test]
    fn next_episode_follows_the_one_playing() {
        let ep = |id: &str, season, number| MediaItem {
            id: id.into(),
            item_type: "Episode".into(),
            season_number: Some(season),
            episode_number: Some(number),
            ..Default::default()
        };
        let all = [
            ep("sp1", 0, 1),
            ep("s1e1", 1, 1),
            ep("s1e1-copy", 1, 1),
            ep("s1e2", 1, 2),
            ep("s2e1", 2, 1),
        ];
        let after = |i: usize| following_episode(&all[i], &all).map(|e| e.id);
        assert_eq!(after(0), None);
        assert_eq!(after(1).as_deref(), Some("s1e2"));
        assert_eq!(after(3).as_deref(), Some("s2e1"));
        assert_eq!(after(4), None);
        let movie = MediaItem {
            item_type: "Movie".into(),
            ..all[1].clone()
        };
        assert!(following_episode(&movie, &all).is_none());
    }

    #[test]
    fn mal_only_writes_on_plain_apply() {
        for (apply, dry_run) in [(false, false), (false, true), (true, false), (true, true)] {
            let body = mal_body(apply, dry_run);
            let writes = body["apply"] == true && body["dry_run"] == false;
            assert_eq!(writes, apply && !dry_run);
        }
        assert_eq!(
            mal_body(false, true),
            json!({ "apply": true, "dry_run": true })
        );
    }

    #[test]
    fn errors_are_readable() {
        let text = |body| error_text(body);
        assert_eq!(text(r#"{"error":"bad key"}"#).as_deref(), Some("bad key"));
        assert_eq!(
            text("Failed to parse\nmore").as_deref(),
            Some("Failed to parse")
        );
        assert_eq!(text("{}"), None);
        assert_eq!(text(""), None);
    }

    #[test]
    fn a_partly_failed_season_is_an_error() {
        let reply = json!({ "ok": false, "queued": ["a"], "skipped": [], "failed": [{}] });
        assert!(matches!(
            season_toast(2, &reply),
            DaemonResp::Toast { is_error: true, .. }
        ));
        let reply = json!({ "ok": true, "queued": ["a"], "skipped": [], "failed": [] });
        assert!(matches!(
            season_toast(2, &reply),
            DaemonResp::Toast {
                is_error: false,
                ..
            }
        ));
    }
}
