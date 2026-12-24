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
    AdminOverview, AudioDeviceInfo, ClipExportRequest, ClipExportResult, DownloadJob, HomePayload,
    ItemDetailPayload, MediaItem, MediaSegment, PersonPayload, PlaybackSnapshot, QueueEntry,
    RemoteSearchResult, SeerrSearchResult, SyncPlayGroup, TrackDecision,
};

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
    MalSync {
        apply: bool,
    },
    SaveConfig(Config),
    // Admin
    FetchAdminOverview,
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
    },
    Queue(Vec<QueueEntry>),
    Downloads(Vec<DownloadJob>),
    ArtworkLoaded {
        cache_key: String,
        image: Image,
    },
    ClipExported(ClipExportResult),
    SyncPlayGroups(Vec<SyncPlayGroup>),
    RoomFilterResults(Vec<MediaItem>),
    AdminOverview(AdminOverview),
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

    loop {
        if let Ok(resp) = client.get(format!("{base}/events")).send().await
            && resp.status().is_success()
        {
            let mut stream = resp.bytes_stream();
            let mut buf = String::new();
            while let Some(Ok(chunk)) = stream.next().await {
                buf.push_str(&String::from_utf8_lossy(&chunk));
                while let Some(pos) = buf.find("\n\n") {
                    let block = buf[..pos].to_string();
                    buf.drain(..pos + 2);
                    let mut event_name = String::new();
                    let mut data_line = String::new();
                    for line in block.lines() {
                        if let Some(e) = line.strip_prefix("event:") {
                            event_name = e.trim().to_string();
                        } else if let Some(d) = line.strip_prefix("data:") {
                            data_line.push_str(d.trim());
                        }
                    }
                    if !data_line.is_empty()
                        && let Ok(v) = serde_json::from_str::<Value>(&data_line)
                    {
                        let payload = v.get("payload").cloned().unwrap_or(v);
                        if event_name == "playback.command" {
                            let _ = tx.send(DaemonResp::RemoteCommand(payload));
                            waker();
                        } else if event_name == "sync.updated" {
                            let _ = tx
                                .send(DaemonResp::RemoteCommand(json!({ "cmd": "refresh_home" })));
                            waker();
                        } else if event_name == "download.progress"
                            || event_name == "download.removed"
                        {
                            let _ = tx.send(DaemonResp::RemoteCommand(
                                json!({ "cmd": "refresh_downloads" }),
                            ));
                            waker();
                        } else if event_name == "queue.updated" {
                            let _ = tx
                                .send(DaemonResp::RemoteCommand(json!({ "cmd": "refresh_queue" })));
                            waker();
                        }
                    }
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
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

    match req {
        DaemonReq::FetchHome => {
            if let Ok(resp) = http.get(format!("{base}/home")).send().await
                && let Ok(home) = resp.json::<HomePayload>().await
            {
                send(DaemonResp::Home(home));
            }
        }
        DaemonReq::TriggerSync => match http.post(format!("{base}/sync")).send().await {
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
        },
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
            let url = format!(
                "{base}/search?q={}&limit=30&seerr={seerr}",
                urlencoding::encode(&query)
            );
            if let Ok(resp) = http.get(&url).send().await
                && let Ok(v) = resp.json::<Value>().await
            {
                let local: Vec<MediaItem> =
                    serde_json::from_value(v["local"].clone()).unwrap_or_default();
                let seerr: Vec<SeerrSearchResult> =
                    serde_json::from_value(v["seerr"].clone()).unwrap_or_default();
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
        } => {
            let det_url = format!("{base}/items/{}", urlencoding::encode(&item_id));
            let Ok(resp) = http.get(&det_url).send().await else {
                send(DaemonResp::Toast {
                    title: "failed to load item for playback".into(),
                    body: None,
                    is_error: true,
                });
                return;
            };
            let Ok(detail) = resp.json::<ItemDetailPayload>().await else {
                return;
            };
            // If user clicked Play on a Series, jump directly to its next episode!
            let play_item = if detail.item.item_type == "Series" {
                detail.next_episode.clone().unwrap_or(detail.item)
            } else {
                detail.item
            };
            let pid = play_item.id.clone();

            let (dec_r, seg_r, delay_r, speed_r) = tokio::join!(
                http.get(format!(
                    "{base}/tracks/{}/decide",
                    urlencoding::encode(&pid)
                ))
                .send(),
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

            let mut decision = match dec_r {
                Ok(r) => r
                    .json::<TrackDecision>()
                    .await
                    .unwrap_or_else(|_| TrackDecision {
                        item_id: pid.clone(),
                        series_id: play_item.series_id.clone(),
                        audio_index: None,
                        subtitle_index: None,
                        secondary_subtitle_index: None,
                        reason: "default".into(),
                        source: "heuristic".into(),
                        confidence: 0.5,
                        stream_signature: String::new(),
                    }),
                Err(_) => TrackDecision {
                    item_id: pid.clone(),
                    series_id: play_item.series_id.clone(),
                    audio_index: None,
                    subtitle_index: None,
                    secondary_subtitle_index: None,
                    reason: "default".into(),
                    source: "heuristic".into(),
                    confidence: 0.5,
                    stream_signature: String::new(),
                },
            };
            if let Some(a) = audio_override {
                decision.audio_index = Some(a);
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

            // Pre-warm next episode in background if available!
            if let Some(next_ep) = detail.next_episode.filter(|e| e.id != pid) {
                let _ = http
                    .post(format!(
                        "{base}/items/{}/prewarm",
                        urlencoding::encode(&next_ep.id)
                    ))
                    .send()
                    .await;
            }

            send(DaemonResp::ReadyToPlay {
                item: play_item,
                decision,
                segments,
                start_secs: resume_pos,
                sub_delay_secs,
                speed,
                stream_url,
            });
        }
        DaemonReq::SaveTrackOverride {
            item_id,
            audio_index,
            subtitle_index,
            secondary_subtitle_index,
            series_wide,
        } => {
            let _ = http
                .post(format!(
                    "{base}/tracks/{}/override",
                    urlencoding::encode(&item_id)
                ))
                .json(&json!({
                    "audio_index": audio_index,
                    "subtitle_index": subtitle_index,
                    "secondary_subtitle_index": secondary_subtitle_index,
                    "series_wide": series_wide,
                }))
                .send()
                .await;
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
            let _ = http
                .post(format!(
                    "{base}/items/{}/played",
                    urlencoding::encode(&item_id)
                ))
                .json(&json!({ "value": played }))
                .send()
                .await;
            send(DaemonResp::Toast {
                title: if played {
                    "marked watched".into()
                } else {
                    "marked unwatched".into()
                },
                body: None,
                is_error: false,
            });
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
            match http
                .post(format!("{base}/downloads/{}", urlencoding::encode(&id)))
                .send()
                .await
            {
                Ok(r) if r.status().is_success() => {
                    send(DaemonResp::Toast {
                        title: "downloading for offline playback".into(),
                        body: None,
                        is_error: false,
                    });
                }
                _ => send(DaemonResp::Toast {
                    title: "offline download failed".into(),
                    body: None,
                    is_error: true,
                }),
            }
            if let Ok(r) = http.get(format!("{base}/downloads")).send().await
                && let Ok(d) = r.json::<Vec<DownloadJob>>().await
            {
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
                let arc: Arc<[u8]> = Arc::from(bytes.to_vec().into_boxed_slice());
                let img = images.load(arc);
                img.warm();
                send(DaemonResp::ArtworkLoaded {
                    cache_key,
                    image: img,
                });
            }
        }
        DaemonReq::ExportClip(req) => {
            match http
                .post(format!("{base}/clips/export"))
                .json(&req)
                .send()
                .await
            {
                Ok(r) if r.status().is_success() => {
                    if let Ok(res) = r.json::<ClipExportResult>().await {
                        send(DaemonResp::ClipExported(res));
                    }
                }
                _ => send(DaemonResp::Toast {
                    title: "clip export failed".into(),
                    body: None,
                    is_error: true,
                }),
            }
        }
        DaemonReq::SeerrRequest {
            media_type,
            tmdb_id,
        } => {
            match http
                .post(format!("{base}/seerr/request"))
                .json(&json!({ "media_type": media_type, "tmdb_id": tmdb_id }))
                .send()
                .await
            {
                Ok(r) if r.status().is_success() => send(DaemonResp::Toast {
                    title: "requested via Seerr".into(),
                    body: Some("sent to Sonarr/Radarr".into()),
                    is_error: false,
                }),
                _ => send(DaemonResp::Toast {
                    title: "Seerr request failed".into(),
                    body: None,
                    is_error: true,
                }),
            }
        }
        DaemonReq::FetchSyncPlay => {
            if let Ok(r) = http.get(format!("{base}/syncplay")).send().await
                && let Ok(g) = r.json::<Vec<SyncPlayGroup>>().await
            {
                send(DaemonResp::SyncPlayGroups(g));
            }
        }
        DaemonReq::SyncPlayCreate(name) => {
            let _ = http
                .post(format!("{base}/syncplay/new"))
                .json(&json!({ "name": name }))
                .send()
                .await;
            if let Ok(r) = http.get(format!("{base}/syncplay")).send().await
                && let Ok(g) = r.json::<Vec<SyncPlayGroup>>().await
            {
                send(DaemonResp::SyncPlayGroups(g));
            }
            send(DaemonResp::Toast {
                title: "created SyncPlay room".into(),
                body: None,
                is_error: false,
            });
        }
        DaemonReq::SyncPlayJoin(gid) => {
            let _ = http
                .post(format!("{base}/syncplay/join"))
                .json(&json!({ "group_id": gid }))
                .send()
                .await;
            send(DaemonResp::Toast {
                title: "joined SyncPlay room".into(),
                body: None,
                is_error: false,
            });
        }
        DaemonReq::SyncPlayLeave => {
            let _ = http.post(format!("{base}/syncplay/leave")).send().await;
            send(DaemonResp::Toast {
                title: "left SyncPlay room".into(),
                body: None,
                is_error: false,
            });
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
        DaemonReq::MalSync { apply } => {
            match http
                .post(format!("{base}/mal/sync"))
                .json(&json!({ "apply": apply }))
                .send()
                .await
            {
                Ok(r) if r.status().is_success() => {
                    let v: Value = r.json().await.unwrap_or_default();
                    let snippet = v["output"]
                        .as_str()
                        .unwrap_or("done")
                        .lines()
                        .rev()
                        .take(2)
                        .collect::<Vec<_>>()
                        .into_iter()
                        .rev()
                        .collect::<Vec<_>>()
                        .join(" · ");
                    send(DaemonResp::Toast {
                        title: "mal-sync complete".into(),
                        body: Some(snippet),
                        is_error: false,
                    });
                }
                _ => send(DaemonResp::Toast {
                    title: "mal-sync failed".into(),
                    body: None,
                    is_error: true,
                }),
            }
        }
        DaemonReq::SaveConfig(cfg) => {
            let _ = http.post(format!("{base}/config")).json(&cfg).send().await;
        }
        // ---- Admin ----
        DaemonReq::FetchAdminOverview => {
            if let Ok(r) = http.get(format!("{base}/admin/overview")).send().await
                && let Ok(ov) = r.json::<AdminOverview>().await
            {
                send(DaemonResp::AdminOverview(ov));
            }
        }
        DaemonReq::AdminScan => match http.post(format!("{base}/admin/scan")).send().await {
            Ok(r) if r.status().is_success() => send(DaemonResp::Toast {
                title: "jellyfin library scan started".into(),
                body: None,
                is_error: false,
            }),
            _ => send(DaemonResp::Toast {
                title: "library scan failed".into(),
                body: None,
                is_error: true,
            }),
        },
        DaemonReq::AdminTaskRun(id) => {
            let _ = http
                .post(format!(
                    "{base}/admin/tasks/{}/run",
                    urlencoding::encode(&id)
                ))
                .send()
                .await;
            send(DaemonResp::Toast {
                title: "scheduled task started".into(),
                body: None,
                is_error: false,
            });
        }
        DaemonReq::AdminTaskStop(id) => {
            let _ = http
                .post(format!(
                    "{base}/admin/tasks/{}/stop",
                    urlencoding::encode(&id)
                ))
                .send()
                .await;
            send(DaemonResp::Toast {
                title: "scheduled task stopped".into(),
                body: None,
                is_error: false,
            });
        }
        DaemonReq::AdminUserCreate { name, password } => {
            match http
                .post(format!("{base}/admin/users"))
                .json(&json!({ "name": name, "password": password }))
                .send()
                .await
            {
                Ok(r) if r.status().is_success() => {
                    send(DaemonResp::Toast {
                        title: format!("created user '{name}'"),
                        body: None,
                        is_error: false,
                    });
                    if let Ok(ov_r) = http.get(format!("{base}/admin/overview")).send().await
                        && let Ok(ov) = ov_r.json::<AdminOverview>().await
                    {
                        send(DaemonResp::AdminOverview(ov));
                    }
                }
                Ok(r) => send(DaemonResp::Toast {
                    title: format!("failed to create user ({})", r.status()),
                    body: None,
                    is_error: true,
                }),
                Err(e) => send(DaemonResp::Toast {
                    title: "user creation error".into(),
                    body: Some(e.to_string()),
                    is_error: true,
                }),
            }
        }
        DaemonReq::AdminUserDelete(id) => {
            let _ = http
                .delete(format!("{base}/admin/users/{}", urlencoding::encode(&id)))
                .send()
                .await;
            if let Ok(ov_r) = http.get(format!("{base}/admin/overview")).send().await
                && let Ok(ov) = ov_r.json::<AdminOverview>().await
            {
                send(DaemonResp::AdminOverview(ov));
            }
            send(DaemonResp::Toast {
                title: "user deleted".into(),
                body: None,
                is_error: false,
            });
        }
        DaemonReq::AdminUserPolicy {
            user_id,
            is_admin,
            is_disabled,
            enable_video_transcoding,
        } => {
            let _ = http
                .post(format!(
                    "{base}/admin/users/{}/policy",
                    urlencoding::encode(&user_id)
                ))
                .json(&json!({
                    "is_admin": is_admin,
                    "is_disabled": is_disabled,
                    "enable_video_transcoding": enable_video_transcoding,
                }))
                .send()
                .await;
            if let Ok(ov_r) = http.get(format!("{base}/admin/overview")).send().await
                && let Ok(ov) = ov_r.json::<AdminOverview>().await
            {
                send(DaemonResp::AdminOverview(ov));
            }
            send(DaemonResp::Toast {
                title: "updated user policy".into(),
                body: None,
                is_error: false,
            });
        }
        DaemonReq::AdminApiKeyCreate(app_name) => {
            match http
                .post(format!("{base}/admin/api-keys"))
                .json(&json!({ "name": app_name }))
                .send()
                .await
            {
                Ok(r) if r.status().is_success() => {
                    if let Ok(ov_r) = http.get(format!("{base}/admin/overview")).send().await
                        && let Ok(ov) = ov_r.json::<AdminOverview>().await
                    {
                        send(DaemonResp::AdminOverview(ov));
                    }
                    send(DaemonResp::Toast {
                        title: format!("created api key for '{app_name}'"),
                        body: None,
                        is_error: false,
                    });
                }
                _ => send(DaemonResp::Toast {
                    title: "failed to create api key".into(),
                    body: None,
                    is_error: true,
                }),
            }
        }
        DaemonReq::AdminApiKeyRevoke(key) => {
            let _ = http
                .delete(format!(
                    "{base}/admin/api-keys/{}",
                    urlencoding::encode(&key)
                ))
                .send()
                .await;
            if let Ok(ov_r) = http.get(format!("{base}/admin/overview")).send().await
                && let Ok(ov) = ov_r.json::<AdminOverview>().await
            {
                send(DaemonResp::AdminOverview(ov));
            }
            send(DaemonResp::Toast {
                title: "api key revoked".into(),
                body: None,
                is_error: false,
            });
        }
        DaemonReq::AdminLogRead(name) => {
            let url = format!("{base}/admin/logs/{}?tail=180", urlencoding::encode(&name));
            if let Ok(r) = http.get(&url).send().await
                && let Ok(v) = r.json::<Value>().await
            {
                send(DaemonResp::AdminLogContent {
                    name,
                    content: v["content"].as_str().unwrap_or("").to_string(),
                });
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
            match http
                .post(format!(
                    "{base}/admin/identify/apply/{}",
                    urlencoding::encode(&item_id)
                ))
                .json(&json!({ "result": result, "replace_images": true }))
                .send()
                .await
            {
                Ok(r) if r.status().is_success() => send(DaemonResp::Toast {
                    title: "metadata updated & images refreshed".into(),
                    body: None,
                    is_error: false,
                }),
                _ => send(DaemonResp::Toast {
                    title: "failed to apply metadata match".into(),
                    body: None,
                    is_error: true,
                }),
            }
        }
        DaemonReq::AdminItemRefresh(id) => {
            let _ = http
                .post(format!(
                    "{base}/admin/items/{}/refresh",
                    urlencoding::encode(&id)
                ))
                .send()
                .await;
            send(DaemonResp::Toast {
                title: "metadata refresh queued".into(),
                body: None,
                is_error: false,
            });
        }
    }
}
