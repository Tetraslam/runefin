use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rune::{Image, ImageCache, NativeSurface, TextEdit, Tx, Waker};
use rune_ui::{
    ChordState, ConfirmState, Density, PaletteState, SearchBarState, SidebarState, Toast, ToastHost,
};

use runefin_core::config::Config;
use runefin_core::models::{
    AdminOverview, AudioDeviceInfo, ClipExportRequest, DownloadJob, HomePayload, ItemDetailPayload,
    MediaItem, MediaSegment, PersonPayload, PlaybackSnapshot, QueueEntry, RemoteSearchResult,
    SeerrSearchResult, SyncPlayGroup, TrackDecision,
};
use runefin_player::{LoadRequest, PlayerCmd, PlayerEngine};

use crate::client::{DaemonBridge, DaemonReq, DaemonResp};
use crate::theme::RunefinTheme;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    Home,
    Library(String),
    Detail(String),
    Person(String),
    Studio(String),
    Queue,
    Downloads,
    SyncPlay,
    Player,
    Admin(AdminTab),
    Settings,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdminTab {
    DailyOps,
    Users,
    Tasks,
    KeysPlugins,
    Logs,
}

impl AdminTab {
    pub fn id(self) -> &'static str {
        match self {
            Self::DailyOps => "ops",
            Self::Users => "users",
            Self::Tasks => "tasks",
            Self::KeysPlugins => "keys",
            Self::Logs => "logs",
        }
    }

    pub fn from_id(s: &str) -> Self {
        match s {
            "users" => Self::Users,
            "tasks" => Self::Tasks,
            "keys" => Self::KeysPlugins,
            "logs" => Self::Logs,
            _ => Self::DailyOps,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Dialog {
    CreateUser,
    CreateApiKey,
    Identify { item_id: String, item_type: String },
    AudioOutput,
    TrackPicker,
    Shortcuts,
}

#[derive(Default)]
pub struct AdminForms {
    pub new_user_name: TextEdit,
    pub new_user_password: TextEdit,
    pub new_user_error: Option<String>,
    pub new_key_app: TextEdit,
    pub new_key_error: Option<String>,
    pub identify_query: TextEdit,
    pub identify_year: TextEdit,
    pub identify_results: Vec<RemoteSearchResult>,
    pub delete_user_confirm: HashMap<String, ConfirmState>,
    pub revoke_key_confirm: HashMap<String, ConfirmState>,
    pub selected_log: Option<String>,
    pub log_content: String,
}

pub struct App {
    pub config: Config,
    pub theme: RunefinTheme,
    pub dark: bool,
    pub density: Density,

    pub route: Route,
    pub prev_route: Route,

    // Chrome state
    pub sidebar: SidebarState,
    pub palette: PaletteState,
    pub toasts: ToastHost,
    pub chord: ChordState,
    pub search_bar: SearchBarState,
    pub dialog: Option<Dialog>,

    // Data from `runefind`
    pub home: Option<HomePayload>,
    pub library_items: HashMap<String, Vec<MediaItem>>,
    pub library_unwatched: bool,
    pub library_sort: String,
    pub detail: Option<ItemDetailPayload>,
    pub detail_season: usize,
    pub person: Option<PersonPayload>,
    pub studio: Option<PersonPayload>,
    pub search_local: Vec<MediaItem>,
    pub search_seerr: Vec<SeerrSearchResult>,
    pub queue: Vec<QueueEntry>,
    pub downloads: Vec<DownloadJob>,
    pub syncplay_groups: Vec<SyncPlayGroup>,
    pub syncplay_new_room: TextEdit,
    pub room_other_users: TextEdit,
    pub room_max_mins: TextEdit,
    pub room_exclude_anime: bool,
    pub room_results: Vec<MediaItem>,
    pub admin: Option<AdminOverview>,
    pub admin_forms: AdminForms,

    // Artwork cache (off-UI-thread decode via Rune ImageCache)
    pub images: Option<Arc<ImageCache>>,
    pub artwork: HashMap<String, Image>,
    pub artwork_inflight: HashSet<String>,

    // Embedded Zero-Copy Player
    pub surface: NativeSurface,
    pub player: Option<PlayerEngine>,
    pub active_item: Option<MediaItem>,
    pub active_decision: Option<TrackDecision>,
    pub active_segments: Vec<MediaSegment>,
    pub playback: PlaybackSnapshot,
    pub audio_devices: Vec<AudioDeviceInfo>,
    pub pip_mode: bool,
    pub hud_visible: bool,
    pub hud_last_touch: Instant,
    pub last_progress_push: Instant,
    pub last_state_push: Instant,
    pub last_skipped_seg_id: Option<String>,

    // Bridge
    pub bridge: Option<DaemonBridge>,
    pub waker: Option<Waker>,
}

impl App {
    pub fn new() -> Self {
        let config = Config::load_or_default();
        let dark = config.dark_mode;
        Self {
            config,
            theme: RunefinTheme::ScreeningRoom,
            dark,
            density: Density::Standard,
            route: Route::Home,
            prev_route: Route::Home,
            sidebar: SidebarState::default(),
            palette: PaletteState::default(),
            toasts: ToastHost::default(),
            chord: ChordState::new("g"),
            search_bar: SearchBarState::default(),
            dialog: None,
            home: None,
            library_items: HashMap::new(),
            library_unwatched: false,
            library_sort: "title".into(),
            detail: None,
            detail_season: 0,
            person: None,
            studio: None,
            search_local: Vec::new(),
            search_seerr: Vec::new(),
            queue: Vec::new(),
            downloads: Vec::new(),
            syncplay_groups: Vec::new(),
            syncplay_new_room: TextEdit::new("softmax movie night"),
            room_other_users: TextEdit::new("arav"),
            room_max_mins: TextEdit::new("135"),
            room_exclude_anime: false,
            room_results: Vec::new(),
            admin: None,
            admin_forms: AdminForms::default(),
            images: None,
            artwork: HashMap::new(),
            artwork_inflight: HashSet::new(),
            surface: NativeSurface::new(),
            player: None,
            active_item: None,
            active_decision: None,
            active_segments: Vec::new(),
            playback: PlaybackSnapshot {
                speed: 1.0,
                volume: 100.0,
                ..PlaybackSnapshot::default()
            },
            audio_devices: Vec::new(),
            pip_mode: false,
            hud_visible: true,
            hud_last_touch: Instant::now(),
            last_progress_push: Instant::now(),
            last_state_push: Instant::now(),
            last_skipped_seg_id: None,
            bridge: None,
            waker: None,
        }
    }

    pub fn setup(&mut self, waker: Waker) {
        self.surface.set_waker(waker.clone());
        let img_cache = Arc::new(ImageCache::new(waker.clone()));
        let bridge = DaemonBridge::spawn(
            self.config.daemon_base_url(),
            waker.clone(),
            img_cache.clone(),
        );
        bridge.send(DaemonReq::FetchHome);
        bridge.send(DaemonReq::FetchQueue);
        bridge.send(DaemonReq::FetchDownloads);

        let engine = PlayerEngine::spawn(self.surface.clone(), self.config.playback.clone());

        self.images = Some(img_cache);
        self.bridge = Some(bridge);
        self.player = Some(engine);
        self.waker = Some(waker);

        // Optional scene selector via env for deterministic headless `--out`/`--snap` inspection!
        if let Ok(scene) = std::env::var("RUNEFIN_SCENE") {
            match scene.as_str() {
                "admin" => {
                    self.route = Route::Admin(AdminTab::DailyOps);
                    self.send(DaemonReq::FetchAdminOverview);
                }
                "admin-users" => {
                    self.route = Route::Admin(AdminTab::Users);
                    self.send(DaemonReq::FetchAdminOverview);
                }
                "settings" => self.route = Route::Settings,
                "syncplay" => {
                    self.route = Route::SyncPlay;
                    self.send(DaemonReq::FetchSyncPlay);
                }
                "queue" => self.route = Route::Queue,
                "downloads" => self.route = Route::Downloads,
                "detail" => {
                    if let Ok(id) = std::env::var("RUNEFIN_ITEM") {
                        self.route = Route::Detail(id.clone());
                        self.send(DaemonReq::FetchDetail(id));
                    }
                }
                _ => {}
            }
        }
    }

    pub fn send(&self, req: DaemonReq) {
        if let Some(ref b) = self.bridge {
            b.send(req);
        }
    }

    pub fn toast(&mut self, title: impl Into<String>, body: Option<String>, tx: &mut Tx) {
        let mut t = Toast::new(title.into());
        if let Some(b) = body {
            t = t.description(b);
        }
        self.toasts.push(t, tx);
    }

    pub fn navigate(&mut self, next: Route) {
        if self.route != next {
            if self.route != Route::Player {
                self.prev_route = self.route.clone();
            }
            if self.route == Route::Player && self.playback.active {
                self.pip_mode = true;
            }
            if next == Route::Player {
                self.pip_mode = false;
                self.touch_hud();
            }
            self.route = next.clone();
            match next {
                Route::Home => self.send(DaemonReq::FetchHome),
                Route::Library(ref id) => self.send(DaemonReq::FetchLibrary {
                    library_id: id.clone(),
                    unwatched: self.library_unwatched,
                    sort: self.library_sort.clone(),
                    filter: self.search_bar.query().to_string(),
                }),
                Route::Detail(ref id) => {
                    self.detail_season = 0;
                    self.send(DaemonReq::FetchDetail(id.clone()));
                    self.send(DaemonReq::Prewarm(id.clone()));
                }
                Route::Person(ref name) => self.send(DaemonReq::FetchPerson(name.clone())),
                Route::Studio(ref name) => self.send(DaemonReq::FetchStudio(name.clone())),
                Route::Queue => self.send(DaemonReq::FetchQueue),
                Route::Downloads => self.send(DaemonReq::FetchDownloads),
                Route::SyncPlay => self.send(DaemonReq::FetchSyncPlay),
                Route::Admin(_) => self.send(DaemonReq::FetchAdminOverview),
                Route::Player | Route::Settings => {}
            }
        }
    }

    pub fn play_item(&mut self, item_id: String, start_secs: Option<f64>) {
        self.send(DaemonReq::DecideTracksAndPlay {
            item_id,
            start_secs,
            audio_override: None,
            sub_override: None,
        });
    }

    pub fn touch_hud(&mut self) {
        self.hud_visible = true;
        self.hud_last_touch = Instant::now();
    }

    pub fn request_artwork(&mut self, item_id: &str, kind: &str, width: u32) {
        if item_id.is_empty() {
            return;
        }
        let key = format!("{item_id}:{kind}:{width}");
        if self.artwork.contains_key(&key) || self.artwork_inflight.contains(&key) {
            return;
        }
        self.artwork_inflight.insert(key.clone());
        self.send(DaemonReq::FetchArtwork {
            cache_key: key,
            item_id: item_id.to_string(),
            kind: kind.to_string(),
            width,
        });
    }

    pub fn get_artwork(&self, item_id: &str, kind: &str, width: u32) -> Option<&Image> {
        let key = format!("{item_id}:{kind}:{width}");
        self.artwork.get(&key)
    }

    /// Drains async responses from `runefind` and polls live `PlayerEngine` telemetry.
    /// Returns `true` only when visible state changed so Rune rests at 0% CPU when idle.
    pub fn poll(&mut self, tx: &mut Tx) -> bool {
        let mut changed = false;
        let mut msgs = Vec::new();
        if let Some(ref b) = self.bridge {
            while let Ok(m) = b.rx.try_recv() {
                msgs.push(m);
            }
        }
        if !msgs.is_empty() {
            changed = true;
        }

        for msg in msgs {
            match msg {
                DaemonResp::Home(h) => {
                    // Warm hero backdrop + top shelf posters off the UI thread using exact card_art_spec keys!
                    let mut warm_list = Vec::new();
                    if let Some(ref hero) = h.hero {
                        warm_list.push((hero.poster_item_id().to_string(), "Backdrop", 1280u32));
                        warm_list.push((hero.poster_item_id().to_string(), "Primary", 320u32));
                    }
                    for it in h.continue_watching.iter().chain(h.next_up.iter()).take(16) {
                        let (id, kind, w) = crate::views::card_art_spec(it, true);
                        warm_list.push((id.to_string(), kind, w));
                    }
                    for it in h.recently_added.iter().take(16) {
                        let (id, kind, w) = crate::views::card_art_spec(it, false);
                        warm_list.push((id.to_string(), kind, w));
                    }
                    self.home = Some(h);
                    for (id, kind, w) in warm_list {
                        self.request_artwork(&id, kind, w);
                    }
                }
                DaemonResp::LibraryItems { library_id, items } => {
                    let warm: Vec<(String, &'static str, u32)> = items
                        .iter()
                        .take(36)
                        .map(|it| {
                            let (id, kind, w) = crate::views::card_art_spec(it, it.is_youtube);
                            (id.to_string(), kind, w)
                        })
                        .collect();
                    self.library_items.insert(library_id, items);
                    for (id, kind, w) in warm {
                        self.request_artwork(&id, kind, w);
                    }
                }
                DaemonResp::Detail(det) => {
                    let id = det.item.poster_item_id().to_string();
                    self.request_artwork(&id, "Backdrop", 1280);
                    self.request_artwork(&id, "Primary", 400);
                    for sim in det.similar.iter().take(8) {
                        let (sid, kind, w) = crate::views::card_art_spec(sim, false);
                        self.request_artwork(sid, kind, w);
                    }
                    self.detail = Some(det);
                }
                DaemonResp::Person(p) => {
                    for it in p.items.iter().take(16) {
                        let (id, kind, w) = crate::views::card_art_spec(it, false);
                        self.request_artwork(id, kind, w);
                    }
                    self.person = Some(p);
                }
                DaemonResp::Studio(p) => {
                    for it in p.items.iter().take(16) {
                        let (id, kind, w) = crate::views::card_art_spec(it, false);
                        self.request_artwork(id, kind, w);
                    }
                    self.studio = Some(p);
                }
                DaemonResp::SearchResults { local, seerr, .. } => {
                    self.search_local = local;
                    self.search_seerr = seerr;
                }
                DaemonResp::ReadyToPlay {
                    item,
                    decision,
                    segments,
                    start_secs,
                    sub_delay_secs,
                    speed,
                    stream_url,
                } => {
                    // Convert Jellyfin stream indices to 1-based mpv track ordinal within each media type!
                    let audio_mpv_id = decision.audio_index.and_then(|jf_idx| {
                        item.streams
                            .iter()
                            .filter(|s| s.stream_type == "Audio")
                            .position(|s| s.index == jf_idx)
                            .map(|p| (p + 1) as i32)
                    });
                    let sub_mpv_id = decision.subtitle_index.and_then(|jf_idx| {
                        item.streams
                            .iter()
                            .filter(|s| s.stream_type == "Subtitle")
                            .position(|s| s.index == jf_idx)
                            .map(|p| (p + 1) as i32)
                    });
                    let subtitle_line = item
                        .series_name
                        .clone()
                        .map(|sn| {
                            if let Some(code) = item.episode_code() {
                                format!("{sn} · {code}")
                            } else {
                                sn
                            }
                        })
                        .unwrap_or_else(|| {
                            item.production_year
                                .map(|y| y.to_string())
                                .unwrap_or_default()
                        });

                    if let Some(ref player) = self.player {
                        player.send(PlayerCmd::Load(LoadRequest {
                            item_id: item.id.clone(),
                            url: stream_url,
                            title: item.name.clone(),
                            subtitle_line,
                            series_id: item.series_id.clone(),
                            start_secs,
                            audio_mpv_id,
                            sub_mpv_id,
                            secondary_sub_mpv_id: None,
                            sub_delay_secs,
                            speed,
                            audio_device_override: self.config.playback.audio_device.clone(),
                        }));
                    }
                    let reason = decision.reason.clone();
                    self.active_item = Some(item);
                    self.active_decision = Some(decision);
                    self.active_segments = segments;
                    self.last_skipped_seg_id = None;
                    self.pip_mode = false;
                    if self.route != Route::Player {
                        self.prev_route = self.route.clone();
                    }
                    self.route = Route::Player;
                    self.touch_hud();
                    self.toast("direct play", Some(reason), tx);
                }
                DaemonResp::Queue(q) => self.queue = q,
                DaemonResp::Downloads(d) => self.downloads = d,
                DaemonResp::ArtworkLoaded { cache_key, image } => {
                    self.artwork_inflight.remove(&cache_key);
                    self.artwork.insert(cache_key, image);
                }
                DaemonResp::ClipExported(res) => {
                    let body = res
                        .zipline_url
                        .clone()
                        .unwrap_or_else(|| res.local_path.clone());
                    self.toast("clip exported", Some(body), tx);
                }
                DaemonResp::SyncPlayGroups(g) => self.syncplay_groups = g,
                DaemonResp::RoomFilterResults(items) => {
                    for it in items.iter().take(16) {
                        let (id, kind, w) = crate::views::card_art_spec(it, false);
                        self.request_artwork(id, kind, w);
                    }
                    self.room_results = items;
                }
                DaemonResp::AdminOverview(ov) => self.admin = Some(ov),
                DaemonResp::AdminLogContent { name, content } => {
                    self.admin_forms.selected_log = Some(name);
                    self.admin_forms.log_content = content;
                }
                DaemonResp::AdminIdentifyResults(r) => {
                    self.admin_forms.identify_results = r;
                }
                DaemonResp::RemoteCommand(cmd) => self.handle_remote_command(&cmd, tx),
                DaemonResp::Toast { title, body, .. } => self.toast(title, body, tx),
            }
        }

        // Pull fresh telemetry from `PlayerEngine`.
        if let Some(ref engine) = self.player {
            let mut snap = engine.snapshot();
            snap.pip_mode = self.pip_mode;
            snap.clip_mark_in = self.playback.clip_mark_in;
            snap.clip_mark_out = self.playback.clip_mark_out;
            let devs = engine.list_audio_devices();
            if !devs.is_empty() && devs.len() != self.audio_devices.len() {
                self.audio_devices = devs.clone();
                self.send(DaemonReq::PushAudioDevices(devs));
            }

            // Auto-skip MediaSegments / SponsorBlock if enabled.
            if snap.active
                && !snap.paused
                && let Some(seg) = self.active_segment_at(snap.position_secs).cloned()
            {
                let should_auto = match seg.kind.as_str() {
                    "Intro" | "Recap" => self.config.playback.auto_skip_intro,
                    "Outro" | "Preview" => self.config.playback.auto_skip_outro,
                    "Sponsor" | "SelfPromo" | "Interaction" => {
                        self.config.playback.sponsorblock_enabled
                    }
                    _ => false,
                };
                if should_auto && self.last_skipped_seg_id.as_deref() != Some(&seg.id) {
                    self.last_skipped_seg_id = Some(seg.id.clone());
                    engine.send(PlayerCmd::SeekAbsolute(seg.end_secs));
                    self.toast(
                        format!("skipped {}", seg.kind.to_ascii_lowercase()),
                        None,
                        tx,
                    );
                }
            }

            // Push live playback snapshot to `runefind` at ~2Hz while active.
            if snap.active && self.last_state_push.elapsed() >= Duration::from_millis(500) {
                self.last_state_push = Instant::now();
                self.send(DaemonReq::PushPlaybackState(snap.clone()));
            }

            // Report Jellyfin progress every 10s while playing.
            if snap.active && self.last_progress_push.elapsed() >= Duration::from_secs(10) {
                self.last_progress_push = Instant::now();
                if let Some(ref item_id) = snap.item_id {
                    self.send(DaemonReq::ReportProgress {
                        item_id: item_id.clone(),
                        position_secs: snap.position_secs,
                        duration_secs: snap.duration_secs,
                        paused: snap.paused,
                        stopped: false,
                        audio_index: snap.audio_index,
                        subtitle_index: snap.subtitle_index,
                    });
                }
            }

            self.playback = snap;
        }

        // Auto-hide player HUD after 2.8s idle while playing.
        if self.route == Route::Player
            && self.playback.active
            && !self.playback.paused
            && self.dialog.is_none()
            && !self.palette.is_open()
            && self.hud_visible
            && self.hud_last_touch.elapsed() >= Duration::from_millis(2800)
        {
            self.hud_visible = false;
            changed = true;
        }
        changed || self.playback.active
    }

    pub fn active_segment_at(&self, pos: f64) -> Option<&MediaSegment> {
        self.active_segments
            .iter()
            .find(|s| pos >= s.start_secs && pos < s.end_secs - 0.5)
    }

    pub fn skip_active_segment(&mut self, tx: &mut Tx) {
        if let Some(seg) = self.active_segment_at(self.playback.position_secs).cloned()
            && let Some(ref p) = self.player
        {
            p.send(PlayerCmd::SeekAbsolute(seg.end_secs));
            self.toast(
                format!("skipped {}", seg.kind.to_ascii_lowercase()),
                None,
                tx,
            );
        }
    }

    pub fn trigger_clip_export(&mut self, upload_zipline: bool, tx: &mut Tx) {
        let Some(ref item) = self.active_item else {
            return;
        };
        let Some(start) = self.playback.clip_mark_in else {
            self.toast("press [ first to mark clip start", None, tx);
            return;
        };
        let end = self
            .playback
            .clip_mark_out
            .unwrap_or(self.playback.position_secs);
        if end <= start + 0.2 {
            self.toast("clip end must be after start mark", None, tx);
            return;
        }
        self.send(DaemonReq::ExportClip(ClipExportRequest {
            item_id: item.id.clone(),
            start_secs: start,
            end_secs: end,
            burn_subs: false,
            subtitle_index: None,
            upload_zipline,
        }));
        self.toast(
            if upload_zipline {
                "exporting clip & uploading to zipline…"
            } else {
                "exporting clip…"
            },
            None,
            tx,
        );
    }

    fn handle_remote_command(&mut self, cmd: &serde_json::Value, tx: &mut Tx) {
        let name = cmd["cmd"].as_str().unwrap_or("");
        match name {
            "refresh_home" => self.send(DaemonReq::FetchHome),
            "refresh_queue" => self.send(DaemonReq::FetchQueue),
            "refresh_downloads" => self.send(DaemonReq::FetchDownloads),
            "play" => {
                if let Some(id) = cmd["item_id"].as_str() {
                    self.send(DaemonReq::DecideTracksAndPlay {
                        item_id: id.to_string(),
                        start_secs: cmd["start_secs"].as_f64(),
                        audio_override: cmd["audio_index"].as_i64().map(|v| v as i32),
                        sub_override: cmd["subtitle_index"].as_i64().map(|v| v as i32),
                    });
                }
            }
            "pause" => {
                if let Some(ref p) = self.player {
                    p.send(PlayerCmd::SetPaused(true));
                }
            }
            "resume" => {
                if let Some(ref p) = self.player {
                    p.send(PlayerCmd::SetPaused(false));
                }
            }
            "toggle" => {
                if let Some(ref p) = self.player {
                    p.send(PlayerCmd::TogglePause);
                }
            }
            "stop" => {
                self.stop_playback();
            }
            "next" => {
                self.send(DaemonReq::QueuePopAndPlay);
            }
            "seek_absolute" => {
                if let (Some(p), Some(s)) = (&self.player, cmd["secs"].as_f64()) {
                    p.send(PlayerCmd::SeekAbsolute(s));
                }
            }
            "seek_relative" => {
                if let (Some(p), Some(s)) = (&self.player, cmd["secs"].as_f64()) {
                    p.send(PlayerCmd::SeekRelative(s));
                }
            }
            "sub_seek" => {
                if let (Some(p), Some(d)) = (&self.player, cmd["dir"].as_i64()) {
                    p.send(PlayerCmd::SubSeek(d as i32));
                }
            }
            "set_audio" => {
                if let (Some(p), Some(i)) = (&self.player, cmd["index"].as_i64()) {
                    p.send(PlayerCmd::SetAudioTrack(Some(i as i32)));
                }
            }
            "set_sub" => {
                if let Some(ref p) = self.player {
                    let idx = cmd["index"].as_i64().map(|v| v as i32);
                    p.send(PlayerCmd::SetSubTrack(idx));
                }
            }
            "set_secondary_sub" => {
                if let Some(ref p) = self.player {
                    let idx = cmd["index"].as_i64().map(|v| v as i32);
                    p.send(PlayerCmd::SetSecondarySubTrack(idx));
                }
            }
            "set_sub_delay" => {
                if let (Some(p), Some(s)) = (&self.player, cmd["secs"].as_f64()) {
                    p.send(PlayerCmd::SetSubDelay(s));
                }
            }
            "set_audio_device" => {
                if let (Some(p), Some(dev)) = (&self.player, cmd["device"].as_str()) {
                    p.send(PlayerCmd::SetAudioDevice(dev.to_string()));
                    self.toast("audio output switched", Some(dev.to_string()), tx);
                }
            }
            "navigate" => match cmd["route"].as_str().unwrap_or("") {
                "detail" => {
                    if let Some(id) = cmd["item_id"].as_str() {
                        self.navigate(Route::Detail(id.to_string()));
                    }
                }
                "admin" => self.navigate(Route::Admin(AdminTab::DailyOps)),
                _ => self.navigate(Route::Home),
            },
            _ => {}
        }
    }

    pub fn stop_playback(&mut self) {
        if let Some(ref item_id) = self.playback.item_id {
            self.send(DaemonReq::ReportProgress {
                item_id: item_id.clone(),
                position_secs: self.playback.position_secs,
                duration_secs: self.playback.duration_secs,
                paused: true,
                stopped: true,
                audio_index: self.playback.audio_index,
                subtitle_index: self.playback.subtitle_index,
            });
        }
        if let Some(ref p) = self.player {
            p.send(PlayerCmd::StopPlayback);
        }
        self.pip_mode = false;
        self.active_item = None;
        if self.route == Route::Player {
            self.route = self.prev_route.clone();
        }
    }
}
