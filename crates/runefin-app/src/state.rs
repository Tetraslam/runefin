use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use rune::tok::motion;
use rune::{Color, Image, ImageCache, NativeSurface, ScrollGlide, TextEdit, Tx, Waker};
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

const HUD_IDLE: Duration = Duration::from_millis(2500);
const SKIP_PILL_IDLE: Duration = Duration::from_secs(5);
const REWIND_CUE: Duration = Duration::from_millis(2400);
const SESSIONS_EVERY: Duration = Duration::from_secs(5);
/// How long an automatic advance may take before its card gives up.
const ADVANCE_TIMEOUT: Duration = Duration::from_secs(20);
const UP_NEXT_SECS: f64 = 15.0;
const HISTORY_CAP: usize = 64;
/// Keep the three media shelf indices stable. Queue entries render between Next Up and Recent.
pub const HOME_QUEUE: usize = 4;

/// Narrowest window with room for the Peek pane beside the grid.
const PEEK_MIN_W: f32 = 1040.0;

/// A keyboard move whose destination depends on laid-out geometry. `App::poll` measures it, then
/// glides one axis of `viewport` until `target` clears its margins.
#[derive(Clone, Debug, PartialEq)]
pub struct ScrollReveal {
    pub viewport: String,
    pub target: String,
    pub horizontal: bool,
    /// Clearance before and after the target.
    pub lead: f32,
    pub trail: f32,
    /// Put the target at `lead` instead of moving the least distance.
    pub align_start: bool,
    /// Measuring before this would see the layout that is about to be replaced.
    pub not_before: Instant,
    /// Frames left to wait for a viewport or target that is not mounted yet.
    pub tries: u8,
}

/// Scroll offset that keeps `[start, start + extent]` clear of both margins, moving as little as
/// possible from `offset`. Margins shrink when the viewport cannot fit them.
fn reveal_offset(
    offset: f32,
    (start, extent): (f32, f32),
    (view, max): (f32, f32),
    (lead, trail): (f32, f32),
    align_start: bool,
) -> f32 {
    let max = max.max(0.0);
    if align_start {
        return (start - lead).clamp(0.0, max);
    }
    if extent >= view {
        return start.clamp(0.0, max);
    }
    let fit = ((view - extent) / (lead + trail).max(1.0)).min(1.0);
    let lo = start + extent + trail * fit - view;
    let hi = start - lead * fit;
    offset.max(lo).min(hi).clamp(0.0, max)
}

struct Capture {
    path: PathBuf,
    url: Option<String>,
    error: Option<&'static str>,
}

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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PlayerPopover {
    #[default]
    None,
    Tracks,
    AudioOutput,
    Speed,
    Chapters,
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
    pub reset_user_id: Option<String>,
    pub reset_password: TextEdit,
    pub reset_error: Option<String>,
    pub message_session_id: Option<String>,
    pub message_text: TextEdit,
    pub stop_session_confirm: HashMap<String, ConfirmState>,
    pub log_filter: u8,
    pub log_requested: Option<String>,
    pub selected_log: Option<String>,
    pub log_content: String,
    pub mal_confirm: ConfirmState,
}

pub struct App {
    pub config: Config,
    pub theme: RunefinTheme,
    pub dark: bool,
    pub density: Density,
    pub win_w: f32,
    pub win_h: f32,

    pub route: Route,
    /// Where Back leads, oldest first. Never holds `Player`, which is left rather than revisited.
    pub route_history: Vec<Route>,
    lib_cursors: HashMap<String, usize>,
    /// Last card used on each collection page, keyed `person:{name}` or `studio:{name}`.
    pub collection_cursors: HashMap<String, usize>,
    /// Keyboard position on each Detail page, by item id.
    pub detail_action_history: HashMap<String, usize>,
    /// Present only when the cursor was in the episode list rather than on an action.
    detail_episode_history: HashMap<String, String>,
    /// Back opened a collection page whose card still needs keyboard focus.
    collection_restore: bool,

    // Chrome state
    pub sidebar: SidebarState,
    pub palette: PaletteState,
    pub palette_query_sent: String,
    pub toasts: ToastHost,
    pub chord: ChordState,
    chord_deadline: Option<Instant>,
    pub search_bar: SearchBarState,
    pub dialog: Option<Dialog>,

    // Spatial keyboard navigation & `post`-style right-hand Peek pane
    pub home_shelf: usize,
    pub home_col: usize,
    /// Hero buttons: 0 play, 1 details, 2 queue, 3 download.
    pub home_hero_btn: usize,
    pub lib_selected: usize,
    pub lib_cols: usize,
    pub peek_open: bool,
    pub peek_item_id: Option<String>,
    pub peek_detail: Option<ItemDetailPayload>,
    /// The keyboard is in the Peek pane rather than the grid.
    pub peek_focus: bool,
    /// Peek buttons: 0 play, 1 open detail, 2 queue, 3 download.
    pub peek_action_btn: usize,
    pub detail_ep_selected: usize,
    /// Detail buttons: 0 play, 1 queue, 2 download, 3 watched, 4 identify.
    pub detail_action_btn: usize,
    /// The keyboard is on the Detail buttons rather than the episode list.
    pub detail_actions_focus: bool,
    pub queue_selected: usize,
    pub downloads_selected: usize,
    /// A known destination: viewport key and its x and y offsets.
    pub scroll_target_pending: Option<(String, f32, f32)>,
    /// Destinations that need measuring first, at most one per viewport and axis.
    pub scroll_reveals: Vec<ScrollReveal>,
    pub blur_pending: bool,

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
    pub syncplay_error: Option<String>,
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
    /// Keyed by artwork cache key, and by item id for the best artwork seen (see `ambient_tint`).
    pub ambient_tints: HashMap<String, Color>,

    // Embedded Zero-Copy Player
    pub surface: NativeSurface,
    pub player: Option<PlayerEngine>,
    pub active_item: Option<MediaItem>,
    pub active_decision: Option<TrackDecision>,
    pub active_segments: Vec<MediaSegment>,
    pub playback: PlaybackSnapshot,
    pub audio_devices: Vec<AudioDeviceInfo>,
    pub pip_mode: bool,
    pub player_popover: PlayerPopover,
    pub scrub_preview_secs: Option<f64>,
    pub rewind_cue_banner: Option<(String, Instant)>,
    pub hud_visible: bool,
    last_sub_pos: i32,
    pub hud_last_touch: Instant,
    /// Active intro/outro segment key and when the skip pill was last revealed.
    pub skip_pill_segment: Option<(String, Instant)>,
    pub skip_pill_visible: bool,
    pub last_progress_push: Instant,
    pub last_state_push: Instant,
    pub last_skipped_seg_id: Option<String>,
    pub stats_for_nerds: bool,
    /// The next episode, seconds until it starts, and whether it will start by itself. The last
    /// is false while paused, blocked by an open panel, or already loading.
    pub up_next_countdown: Option<(MediaItem, f64, bool)>,
    up_next_item: Option<MediaItem>,
    /// Set from the moment the next episode is requested until it is ready.
    advancing_since: Option<Instant>,
    /// Bumped by every newer play, stop or navigation, so a slower reply to an older one is dropped.
    pub play_gen: u64,
    rewind_origin_text: Option<String>,

    /// Text for the clipboard, written on the next poll.
    pub copy_pending: Option<String>,
    captures: (mpsc::Sender<Capture>, mpsc::Receiver<Capture>),
    last_sessions_fetch: Option<Instant>,
    refresh_due: Option<Instant>,
    refresh_ids: HashSet<String>,
    launch_command: Option<serde_json::Value>,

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
            win_w: 1360.0,
            win_h: 860.0,
            route: Route::Home,
            route_history: Vec::new(),
            lib_cursors: HashMap::new(),
            collection_cursors: HashMap::new(),
            detail_action_history: HashMap::new(),
            detail_episode_history: HashMap::new(),
            collection_restore: false,
            sidebar: SidebarState::default(),
            palette: PaletteState::default(),
            palette_query_sent: String::new(),
            toasts: ToastHost::default(),
            chord: ChordState::new("g"),
            chord_deadline: None,
            search_bar: SearchBarState::default(),
            dialog: None,
            home_shelf: 0,
            home_col: 0,
            home_hero_btn: 0,
            lib_selected: 0,
            lib_cols: 5,
            peek_open: true,
            peek_item_id: None,
            peek_detail: None,
            peek_focus: false,
            peek_action_btn: 0,
            detail_ep_selected: 0,
            detail_action_btn: 0,
            detail_actions_focus: true,
            queue_selected: 0,
            downloads_selected: 0,
            scroll_target_pending: None,
            scroll_reveals: Vec::new(),
            blur_pending: false,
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
            syncplay_error: None,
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
            ambient_tints: HashMap::new(),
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
            player_popover: PlayerPopover::None,
            scrub_preview_secs: None,
            rewind_cue_banner: None,
            hud_visible: true,
            last_sub_pos: 100,
            hud_last_touch: Instant::now(),
            skip_pill_segment: None,
            skip_pill_visible: false,
            last_progress_push: Instant::now(),
            last_state_push: Instant::now(),
            last_skipped_seg_id: None,
            stats_for_nerds: false,
            up_next_countdown: None,
            up_next_item: None,
            advancing_since: None,
            play_gen: 0,
            rewind_origin_text: None,
            copy_pending: None,
            captures: mpsc::channel(),
            last_sessions_fetch: None,
            refresh_due: None,
            refresh_ids: HashSet::new(),
            launch_command: None,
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
        // Runs on the first poll, which has the `Tx` that commands need.
        self.launch_command = std::env::args().skip(1).find_map(|a| parse_deeplink(&a));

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
                    self.send(DaemonReq::FetchAdminOverview);
                }
                "queue" => self.route = Route::Queue,
                "downloads" => self.route = Route::Downloads,
                "movies" => {
                    if let Ok(id) = std::env::var("RUNEFIN_LIB") {
                        self.route = Route::Library(id.clone());
                        self.send(DaemonReq::FetchLibrary {
                            library_id: id,
                            unwatched: false,
                            sort: "title".into(),
                            filter: String::new(),
                        });
                    }
                }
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
        if self.route == next {
            return;
        }
        // Admin tabs replace each other in place.
        let same_page = matches!((&self.route, &next), (Route::Admin(_), Route::Admin(_)));
        if !same_page {
            self.push_history();
        }
        self.visit(next, false);
    }

    /// Returns to the previous page, or Home when there is none.
    pub fn go_back(&mut self) {
        while let Some(prev) = self.route_history.pop() {
            if prev != self.route && prev != Route::Player {
                self.visit(prev, true);
                return;
            }
        }
        if self.route != Route::Home {
            self.visit(Route::Home, true);
        }
    }

    fn push_history(&mut self) {
        if self.route == Route::Player || self.route_history.last() == Some(&self.route) {
            return;
        }
        if self.route_history.len() == HISTORY_CAP {
            self.route_history.remove(0);
        }
        self.route_history.push(self.route.clone());
    }

    /// The current collection page's cursor key and card key prefix.
    fn collection_keys(&self) -> Option<(String, &'static str)> {
        match &self.route {
            Route::Person(name) => Some((format!("person:{name}"), "person-card-")),
            Route::Studio(name) => Some((format!("studio:{name}"), "studio-card-")),
            _ => None,
        }
    }

    /// The titles on the current collection page, once they have loaded.
    fn collection_items(&self) -> Option<&[MediaItem]> {
        let (name, page) = match &self.route {
            Route::Person(name) => (name, &self.person),
            Route::Studio(name) => (name, &self.studio),
            _ => return None,
        };
        page.as_ref()
            .filter(|p| p.name.eq_ignore_ascii_case(name))
            .map(|p| p.items.as_slice())
    }

    /// Records the card the keyboard is on, so Back can return to it. Does nothing elsewhere.
    pub fn remember_collection_cursor(&mut self, index: usize) {
        if let Some((key, _)) = self.collection_keys() {
            self.collection_cursors.insert(key, index);
            self.collection_restore = false;
        }
    }

    /// Saves the page's selection before leaving it for `next`.
    fn remember_cursor(&mut self, next: &Route) {
        match (&self.route, next) {
            (Route::Library(id), _) => {
                self.lib_cursors.insert(id.clone(), self.lib_selected);
            }
            (Route::Detail(id), _) => {
                self.detail_action_history
                    .insert(id.clone(), self.detail_action_btn);
                if self.detail_actions_focus {
                    self.detail_episode_history.remove(id);
                } else if let Some(ep) = self.visible_detail_episodes().get(self.detail_ep_selected)
                {
                    self.detail_episode_history
                        .insert(id.clone(), ep.id.clone());
                }
            }
            // Clicked cards never pass through the keyboard cursor.
            (Route::Person(_) | Route::Studio(_), Route::Detail(target)) => {
                let opened = self
                    .collection_items()
                    .and_then(|items| items.iter().position(|it| it.id == *target));
                if let Some(index) = opened {
                    self.remember_collection_cursor(index);
                }
            }
            _ => {}
        }
    }

    /// Puts the keyboard back where it was on this Detail page. The episode needs a loaded page,
    /// so this runs again when the payload arrives.
    fn restore_detail_cursor(&mut self, id: &str) {
        let Some(&action) = self.detail_action_history.get(id) else {
            return;
        };
        self.detail_action_btn = action;
        self.detail_actions_focus = true;
        if let Some(episode) = self.detail_episode_history.get(id).cloned() {
            self.select_episode(&episode);
            self.detail_actions_focus = self.visible_detail_episodes().is_empty();
        }
    }

    /// Focuses the remembered collection card once its page has loaded.
    fn restore_collection_focus(&mut self, tx: &mut Tx) -> bool {
        let target = self.collection_items().and_then(|items| {
            let (key, prefix) = self.collection_keys()?;
            let index = *self.collection_cursors.get(&key)?;
            let item = items.get(index).or(items.last())?;
            Some(format!("{prefix}{}", item.id))
        });
        let Some(target) = target else {
            return false;
        };
        self.collection_restore = false;
        tx.focus_when_shown(target.clone(), true);
        self.push_reveal(ScrollReveal {
            viewport: "coll-scroll".into(),
            target,
            horizontal: false,
            lead: 22.0,
            trail: 22.0,
            align_start: false,
            not_before: Instant::now() + Duration::from_millis(16),
            tries: 3,
        });
        tx.wake_after(Duration::from_millis(16));
        true
    }

    /// Switches page without touching history. `restore` keeps the page's previous selection.
    fn visit(&mut self, next: Route, restore: bool) {
        self.chord.cancel();
        // Going elsewhere abandons a play still being prepared, but not an automatic advance,
        // which the viewer did not ask for from this page. Opening the player abandons nothing.
        if self.advancing_since.is_none() && next != Route::Player {
            self.play_gen += 1;
        }
        if matches!(self.route, Route::Admin(_)) && !matches!(next, Route::Admin(_)) {
            self.admin_forms.reset_user_id = None;
            self.admin_forms.reset_password = TextEdit::default();
            self.admin_forms.reset_error = None;
            self.admin_forms.message_session_id = None;
            self.admin_forms.message_text = TextEdit::default();
            self.admin_forms.delete_user_confirm.clear();
            self.admin_forms.revoke_key_confirm.clear();
            self.admin_forms.stop_session_confirm.clear();
        }
        if self.route == Route::Settings && next != Route::Settings {
            self.admin_forms.mal_confirm.disarm();
        }
        self.remember_cursor(&next);
        if self.route == Route::Player && self.playback.active && !self.pip_mode {
            if self.config.playback.pip_on_leave {
                self.pip_mode = true;
            } else {
                self.stop_playback_only();
            }
        }
        if next == Route::Player {
            self.pip_mode = false;
            self.player_popover = PlayerPopover::None;
            self.touch_hud();
        }
        self.route = next.clone();
        self.blur_pending = true;
        self.peek_focus = false;
        self.scroll_target_pending = None;
        self.scroll_reveals.clear();
        self.collection_restore = restore && matches!(next, Route::Person(_) | Route::Studio(_));
        if !restore && let Some((key, _)) = self.collection_keys() {
            self.collection_cursors.remove(&key);
        }
        match next {
            Route::Home => {
                if !restore {
                    self.home_shelf = 0;
                    self.home_col = 0;
                    self.home_hero_btn = 0;
                }
                self.send(DaemonReq::FetchHome);
            }
            Route::Library(id) => {
                self.lib_selected = if restore {
                    self.lib_cursors.get(&id).copied().unwrap_or(0)
                } else {
                    0
                };
                self.peek_item_id = None;
                self.peek_detail = None;
                self.peek_action_btn = 0;
                self.send(DaemonReq::FetchLibrary {
                    library_id: id,
                    unwatched: self.library_unwatched,
                    sort: self.library_sort.clone(),
                    filter: self.search_bar.query().to_string(),
                });
            }
            Route::Detail(id) => {
                let loaded = self.detail.as_ref().is_some_and(|d| d.item.id == id);
                if !loaded {
                    self.detail = None;
                }
                if !restore || !loaded {
                    self.detail_action_btn = 0;
                    self.detail_actions_focus = true;
                    self.select_next_episode();
                }
                if restore {
                    self.restore_detail_cursor(&id);
                } else {
                    self.detail_action_history.remove(&id);
                    self.detail_episode_history.remove(&id);
                }
                self.send(DaemonReq::FetchDetail(id.clone()));
                self.send(DaemonReq::Prewarm(id));
            }
            Route::Person(name) => {
                self.person = self.person.take().filter(|p| p.name == name);
                self.send(DaemonReq::FetchPerson(name));
            }
            Route::Studio(name) => {
                self.studio = self.studio.take().filter(|p| p.name == name);
                self.send(DaemonReq::FetchStudio(name));
            }
            Route::Queue => {
                self.queue_selected = 0;
                self.send(DaemonReq::FetchQueue);
            }
            Route::Downloads => {
                self.downloads_selected = 0;
                self.send(DaemonReq::FetchDownloads);
            }
            Route::SyncPlay => {
                self.send(DaemonReq::FetchSyncPlay);
                // The guest list comes from the server's users.
                if self.admin.is_none() {
                    self.send(DaemonReq::FetchAdminOverview);
                }
            }
            Route::Admin(_) => self.send(DaemonReq::FetchAdminOverview),
            Route::Player | Route::Settings => {}
        }
        if restore {
            self.reveal_selection(Duration::ZERO);
        }
    }

    pub fn play_item(&mut self, item_id: String, start_secs: Option<f64>) {
        self.prepare_play(item_id, start_secs, None, None);
    }

    fn prepare_play(
        &mut self,
        item_id: String,
        start_secs: Option<f64>,
        audio_override: Option<i32>,
        sub_override: Option<i32>,
    ) {
        // A pending explicit choice wins even if the old episode reaches EOF while
        // the daemon is deciding tracks.
        self.up_next_item = None;
        self.up_next_countdown = None;
        self.advancing_since = None;
        self.request_play(item_id, start_secs, audio_override, sub_override);
    }

    fn request_play(
        &mut self,
        item_id: String,
        start_secs: Option<f64>,
        audio_override: Option<i32>,
        sub_override: Option<i32>,
    ) {
        self.play_gen += 1;
        self.send(DaemonReq::DecideTracksAndPlay {
            item_id,
            start_secs,
            audio_override,
            sub_override,
            play_gen: self.play_gen,
        });
    }

    // ---- Up Next ----

    /// Starts the episode on the Up Next card. False when no card is showing.
    pub fn play_up_next(&mut self) -> bool {
        self.up_next_countdown.is_some() && self.advance()
    }

    /// Hides the Up Next card and lets this episode end without advancing. False when no card is
    /// showing.
    pub fn dismiss_up_next(&mut self) -> bool {
        if self.up_next_countdown.take().is_none() {
            return false;
        }
        self.up_next_item = None;
        if self.advancing_since.take().is_some() {
            self.play_gen += 1;
        }
        true
    }

    fn advance(&mut self) -> bool {
        let Some(id) = self.up_next_item.as_ref().map(|i| i.id.clone()) else {
            return false;
        };
        if self.advancing_since.is_none() {
            self.advancing_since = Some(Instant::now());
            self.request_play(id, None, None, None);
        }
        true
    }

    /// Updates the card from the current snapshot and advances at the real end of the episode.
    fn tick_up_next(&mut self, tx: &mut Tx) {
        if self
            .advancing_since
            .is_some_and(|at| at.elapsed() >= ADVANCE_TIMEOUT)
        {
            self.dismiss_up_next();
            self.advancing_since = None;
            self.toast("couldn't start the next episode", None, tx);
        }
        let pb = &self.playback;
        let left = (pb.duration_secs - pb.position_secs).max(0.0) / pb.speed.clamp(0.25, 4.0);
        let near_end = pb.duration_secs > 30.0 && left <= UP_NEXT_SECS;
        let ours = pb.active && self.is_playing_active_item();
        let Some(next) = self
            .up_next_item
            .as_ref()
            .filter(|_| ours && (pb.eof_reached || near_end))
            .cloned()
        else {
            self.up_next_countdown = None;
            return;
        };
        // mpv holds the last frame by pausing, so a pause only counts before the end.
        let auto = self.advancing_since.is_none()
            && (pb.eof_reached || !(pb.paused || pb.buffering))
            && pb.syncplay_group_id.is_none()
            && self.scrub_preview_secs.is_none()
            && self.player_popover == PlayerPopover::None
            && self.dialog.is_none()
            && !self.palette.is_open();
        let left = if pb.eof_reached { 0.0 } else { left };
        if auto && pb.eof_reached {
            self.advance();
        }
        let auto = auto && self.advancing_since.is_none();
        self.up_next_countdown = Some((next, left, auto));
    }

    /// The engine's snapshot trails a new load briefly. False while it still describes the old one.
    fn is_playing_active_item(&self) -> bool {
        self.active_item
            .as_ref()
            .is_some_and(|i| self.playback.item_id.as_deref() == Some(&i.id))
    }

    /// Reports progress using Jellyfin's stream indexes, never mpv's.
    fn report_progress(&self, stopped: bool) {
        let pb = &self.playback;
        let Some(item_id) = pb.item_id.clone() else {
            return;
        };
        // -1 is Jellyfin's "subtitles off". A track that is on but unmapped stays unreported.
        let subs_off = pb.subtitle_index.is_none() && !pb.tracks.is_empty() && !pb.buffering;
        self.send(DaemonReq::ReportProgress {
            item_id,
            position_secs: pb.position_secs,
            duration_secs: pb.duration_secs,
            paused: pb.paused || stopped,
            stopped,
            audio_index: pb.active_audio_jf_index,
            subtitle_index: pb.active_sub_jf_index.or(subs_off.then_some(-1)),
        });
    }

    pub fn touch_hud(&mut self) {
        let now = Instant::now();
        self.hud_visible = true;
        self.hud_last_touch = now;
        if let Some((_, shown_at)) = &mut self.skip_pill_segment {
            *shown_at = now;
            self.skip_pill_visible = true;
        }
    }

    /// Explicitly docks the active player into corner picture-in-picture and returns to browsing.
    pub fn enter_pip(&mut self) {
        if self.playback.active {
            self.pip_mode = true;
        }
        if self.route == Route::Player {
            self.go_back();
        }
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

    #[allow(dead_code, reason = "used by the Home and Peek view handoff")]
    pub fn ambient_tint(&self, item_id: &str) -> Option<Color> {
        self.ambient_tints.get(item_id).copied()
    }

    // ---- Spatial Keyboard Selection Helpers ----

    /// Returns the items of each active Home shelf in vertical order (after shelf 0 = Hero).
    pub fn home_shelf_items(&self, shelf_idx: usize) -> &[MediaItem] {
        let Some(ref h) = self.home else { return &[] };
        match shelf_idx {
            1 => &h.continue_watching,
            2 => &h.next_up,
            3 => &h.recently_added,
            _ => &[],
        }
    }

    fn home_shelf_key(shelf_idx: usize) -> &'static str {
        match shelf_idx {
            1 => "continue-watching",
            2 => "next-up",
            _ => "recently-added",
        }
    }

    fn home_row_len(&self, shelf: usize) -> usize {
        if shelf == HOME_QUEUE {
            self.home.as_ref().map_or(0, |h| h.queue.len().min(6))
        } else {
            self.home_shelf_items(shelf).len()
        }
    }

    /// Whether the window is wide enough to show Peek beside the grid.
    pub fn can_dock_peek(&self) -> bool {
        self.win_w >= PEEK_MIN_W
    }

    pub fn peek_visible(&self) -> bool {
        self.peek_open && self.can_dock_peek() && matches!(self.route, Route::Library(_))
    }

    /// Moves the keyboard into the Library filter, taking it out of Peek first.
    pub fn focus_library_filter(&mut self, tx: &mut Tx) {
        self.peek_focus = false;
        self.search_bar.open_and_focus("lib-filter-input", tx);
    }

    pub fn toggle_peek(&mut self) {
        self.peek_open = !self.peek_open;
        self.peek_focus = false;
        if self.peek_open {
            self.sync_peek_for_selected_library_item();
        }
        // The grid reflows, so measure once the new columns are laid out.
        self.reveal_selection(Duration::from_millis(32));
    }

    /// How many columns fit in the current page's grid, beside whichever panes are showing.
    pub fn compute_lib_cols(&self, is_youtube: bool) -> usize {
        let sidebar_w = if !self.sidebar.open || self.win_w < crate::COMPACT_W {
            0.0
        } else {
            self.sidebar.width
        };
        let peek_w = if self.peek_visible() { 356.0 } else { 0.0 };
        let avail = (self.win_w - sidebar_w - peek_w - 64.0).max(260.0);
        if is_youtube {
            (((avail + 12.0) / 264.0).floor() as usize).clamp(2, 4)
        } else {
            ((avail / 176.0).floor() as usize).clamp(2, 7)
        }
    }

    /// Returns the currently highlighted item ID across Home, Library, Detail, Queue, or Downloads.
    pub fn selected_item_id(&self) -> Option<String> {
        match &self.route {
            Route::Home => {
                let h = self.home.as_ref()?;
                if self.home_shelf == 0 {
                    h.hero.as_ref().map(|i| i.id.clone())
                } else if self.home_shelf == HOME_QUEUE {
                    h.queue.get(self.home_col).map(|e| e.item_id.clone())
                } else {
                    let list = self.home_shelf_items(self.home_shelf);
                    list.get(self.home_col)
                        .or_else(|| list.first())
                        .map(|i| i.id.clone())
                }
            }
            Route::Library(lib_id) => {
                let list = self.library_items.get(lib_id)?;
                list.get(self.lib_selected).map(|i| i.id.clone())
            }
            Route::Detail(_) => {
                if self.detail_actions_focus {
                    return self.detail_target_id();
                }
                self.visible_detail_episodes()
                    .get(self.detail_ep_selected)
                    .map(|ep| ep.id.clone())
                    .or_else(|| self.detail_target_id())
            }
            Route::Queue => self
                .queue
                .get(self.queue_selected)
                .map(|q| q.item_id.clone()),
            Route::Downloads => self
                .downloads
                .get(self.downloads_selected)
                .map(|d| d.item_id.clone()),
            _ => None,
        }
    }

    /// What the Detail buttons act on: a series stands for its next episode.
    fn detail_target_id(&self) -> Option<String> {
        let det = self.detail.as_ref()?;
        let next = det
            .next_episode
            .as_ref()
            .filter(|_| det.item.item_type == "Series");
        Some(next.unwrap_or(&det.item).id.clone())
    }

    fn detail_season_numbers(&self) -> Vec<i32> {
        let mut nums: Vec<i32> = self
            .detail
            .iter()
            .flat_map(|d| &d.episodes)
            .map(|e| e.season_number.unwrap_or(1))
            .collect();
        nums.sort_unstable();
        nums.dedup();
        nums
    }

    pub fn visible_detail_episodes(&self) -> Vec<&MediaItem> {
        let Some(ref det) = self.detail else {
            return Vec::new();
        };
        let seasons = self.detail_season_numbers();
        let Some(&active) = seasons.get(self.detail_season).or(seasons.first()) else {
            return Vec::new();
        };
        det.episodes
            .iter()
            .filter(|e| e.season_number.unwrap_or(1) == active)
            .collect()
    }

    /// Puts the episode cursor on what Play would start.
    fn select_next_episode(&mut self) {
        self.detail_season = 0;
        self.detail_ep_selected = 0;
        if let Some(target) = self.detail_target_id() {
            self.select_episode(&target);
        }
    }

    /// Moves the episode cursor, and the season with it. Leaves both alone for an unknown episode.
    fn select_episode(&mut self, id: &str) {
        let Some(season) = self
            .detail
            .iter()
            .flat_map(|d| &d.episodes)
            .find(|e| e.id == id)
            .map(|e| e.season_number.unwrap_or(1))
        else {
            return;
        };
        let seasons = self.detail_season_numbers();
        self.detail_season = seasons.iter().position(|n| *n == season).unwrap_or(0);
        self.detail_ep_selected = self
            .visible_detail_episodes()
            .iter()
            .position(|e| e.id == id)
            .unwrap_or(0);
    }

    /// Steps the season on Detail. False when there is none that way.
    pub fn set_season(&mut self, delta: isize) -> bool {
        let count = self.detail_season_numbers().len();
        let Some(next) = self
            .detail_season
            .checked_add_signed(delta)
            .filter(|n| *n < count && matches!(self.route, Route::Detail(_)))
        else {
            return false;
        };
        self.detail_season = next;
        self.detail_ep_selected = 0;
        self.detail_actions_focus = false;
        let art: Vec<_> = self
            .visible_detail_episodes()
            .into_iter()
            .take(12)
            .map(|ep| {
                let (id, kind, w) = crate::views::card_art_spec(ep, true);
                (id.to_owned(), kind, w)
            })
            .collect();
        for (id, kind, w) in art {
            self.request_artwork(&id, kind, w);
        }
        self.reveal_selection(Duration::from_millis(32));
        true
    }

    // ---- Keyboard scrolling ----

    fn push_reveal(&mut self, reveal: ScrollReveal) {
        self.scroll_reveals
            .retain(|r| r.viewport != reveal.viewport || r.horizontal != reveal.horizontal);
        self.scroll_reveals.push(reveal);
    }

    /// Glides the current selection into view, measuring no sooner than `delay` from now.
    fn reveal_selection(&mut self, delay: Duration) {
        let base = ScrollReveal {
            viewport: String::new(),
            target: String::new(),
            horizontal: false,
            lead: 0.0,
            trail: 0.0,
            align_start: false,
            not_before: Instant::now() + delay,
            tries: 3,
        };
        match self.route.clone() {
            Route::Home if self.home_shelf == 0 => {
                self.scroll_reveals.clear();
                self.scroll_target_pending = Some(("home-scroll".into(), 0.0, 0.0));
            }
            Route::Home if self.home_shelf == HOME_QUEUE => {
                self.scroll_target_pending = None;
                if let Some(entry) = self.home.as_ref().and_then(|h| h.queue.get(self.home_col)) {
                    self.push_reveal(ScrollReveal {
                        viewport: "home-scroll".into(),
                        target: format!("home-q-{}", entry.id),
                        lead: 60.0,
                        trail: 28.0,
                        ..base
                    });
                }
            }
            Route::Home => {
                let name = Self::home_shelf_key(self.home_shelf);
                self.scroll_target_pending = None;
                self.push_reveal(ScrollReveal {
                    viewport: "home-scroll".into(),
                    target: format!("shelf-{name}"),
                    lead: 30.0,
                    align_start: true,
                    ..base.clone()
                });
                self.reveal_shelf_card(base);
            }
            Route::Library(id) => {
                let Some(item) = self
                    .library_items
                    .get(&id)
                    .and_then(|v| v.get(self.lib_selected))
                else {
                    return;
                };
                let target = format!("lib-card-{}", item.id);
                self.push_reveal(ScrollReveal {
                    viewport: "lib-scroll".into(),
                    target,
                    lead: 22.0,
                    trail: 22.0,
                    ..base
                });
            }
            Route::Detail(_) if self.detail_actions_focus => {
                self.scroll_reveals.clear();
                self.scroll_target_pending = Some(("detail-scroll".into(), 0.0, 0.0));
            }
            Route::Detail(_) => {
                let Some(target) = self
                    .visible_detail_episodes()
                    .get(self.detail_ep_selected)
                    .map(|ep| format!("ep-wrap-{}", ep.id))
                else {
                    return;
                };
                self.scroll_target_pending = None;
                // One neighbouring row of context.
                self.push_reveal(ScrollReveal {
                    viewport: "detail-scroll".into(),
                    target,
                    lead: 87.0,
                    trail: 87.0,
                    ..base
                });
            }
            _ => {}
        }
    }

    /// Keeps the selected card 28 pt clear of the shelf's edges. The first card always returns to
    /// offset 0, which restores the full gutter however the shelf got where it is.
    fn reveal_shelf_card(&mut self, base: ScrollReveal) {
        let name = Self::home_shelf_key(self.home_shelf);
        let viewport = format!("shelf-scroll-{name}");
        if self.home_col == 0 {
            self.scroll_reveals.retain(|r| r.viewport != viewport);
            self.scroll_target_pending = Some((viewport, 0.0, 0.0));
            return;
        }
        let Some(target) = self
            .home_shelf_items(self.home_shelf)
            .get(self.home_col)
            .map(|it| format!("{name}-card-{}", it.id))
        else {
            return;
        };
        self.scroll_target_pending = None;
        self.push_reveal(ScrollReveal {
            viewport,
            target,
            horizontal: true,
            lead: 28.0,
            trail: 28.0,
            ..base
        });
    }

    fn drain_scrolls(&mut self, tx: &mut Tx) {
        // Glide the whole way. Rune's default first cuts long trips to two viewports.
        let glide = ScrollGlide::new().spring(motion::SNAPPY).pre_jump(false);
        if let Some((key, x, y)) = self.scroll_target_pending.take() {
            tx.scroll_to_glide(key, x, y, glide);
        }
        for reveal in std::mem::take(&mut self.scroll_reveals) {
            if reveal.target.starts_with("home-q-") {
                tx.focus_when_shown(reveal.target.clone(), true);
            }
            let wait = reveal.not_before.saturating_duration_since(Instant::now());
            if !wait.is_zero() {
                tx.wake_after(wait);
                self.scroll_reveals.push(reveal);
                continue;
            }
            // Reads run in order, so the last one sees both rectangles.
            let view_rect = Rc::new(Cell::new(None::<[f32; 4]>));
            let target_rect = Rc::new(Cell::new(None::<[f32; 4]>));
            let (v, t) = (view_rect.clone(), target_rect.clone());
            tx.read_layout(reveal.viewport.clone(), move |_: &mut App, rect, _| {
                v.set(rect)
            });
            tx.read_layout(reveal.target.clone(), move |_: &mut App, rect, _| {
                t.set(rect)
            });
            tx.read_scroll_offset(reveal.viewport.clone(), move |app: &mut App, pos, tx| {
                let axis = usize::from(!reveal.horizontal);
                let measured = (view_rect.get(), target_rect.get(), pos);
                let (Some(view), Some(target), Some(pos)) = measured else {
                    // Not mounted yet, as on the first frame after Back. A newer move wins.
                    let superseded = app.scroll_reveals.iter().any(|r| {
                        r.viewport == reveal.viewport && r.horizontal == reveal.horizontal
                    });
                    if reveal.tries > 0 && !superseded {
                        app.scroll_reveals.push(ScrollReveal {
                            tries: reveal.tries - 1,
                            not_before: Instant::now() + Duration::from_millis(16),
                            ..reveal
                        });
                        tx.wake_after(Duration::from_millis(16));
                    }
                    return;
                };
                let offset = pos.offset[axis];
                let start = offset + target[axis] - view[axis];
                if !start.is_finite() || pos.viewport[axis] <= 0.0 {
                    return;
                }
                let to = reveal_offset(
                    offset,
                    (start, target[axis + 2]),
                    (pos.viewport[axis], pos.max[axis]),
                    (reveal.lead, reveal.trail),
                    reveal.align_start,
                );
                let (x, y) = if reveal.horizontal {
                    (to, 0.0)
                } else {
                    (0.0, to)
                };
                if (to - offset).abs() <= 2.0 * pos.viewport[axis] {
                    tx.scroll_to_with(reveal.viewport, x, y, motion::SNAPPY);
                } else {
                    tx.scroll_to_glide(reveal.viewport, x, y, glide);
                }
            });
        }
    }

    pub fn sync_peek_for_selected_library_item(&mut self) {
        let Route::Library(ref lib_id) = self.route else {
            return;
        };
        let Some(item) = self
            .library_items
            .get(lib_id)
            .and_then(|v| v.get(self.lib_selected))
            .cloned()
        else {
            return;
        };
        if self.peek_item_id.as_deref() == Some(&item.id) {
            return;
        }
        let id = item.id.clone();
        self.peek_item_id = Some(id.clone());
        self.peek_detail = None;
        let art_id = item.poster_item_id().to_string();
        self.request_artwork(&art_id, "Backdrop", 800);
        self.request_artwork(&art_id, "Primary", 320);
        self.send(DaemonReq::FetchDetail(id.clone()));
        self.send(DaemonReq::Prewarm(id));
    }

    pub fn move_selection(&mut self, dx: isize, dy: isize) -> bool {
        match self.route.clone() {
            Route::Home => {
                // Non-empty shelves: 0 = hero, 1 = continue, 2 = next up, 3 = recent
                let mut valid_shelves = Vec::new();
                if self.home.as_ref().and_then(|h| h.hero.as_ref()).is_some() {
                    valid_shelves.push(0usize);
                }
                for s_idx in [1, 2, HOME_QUEUE, 3] {
                    if self.home_row_len(s_idx) > 0 {
                        valid_shelves.push(s_idx);
                    }
                }
                if valid_shelves.is_empty() {
                    return false;
                }
                if dy != 0 {
                    let cur_pos = valid_shelves
                        .iter()
                        .position(|&s| s == self.home_shelf)
                        .unwrap_or(0) as isize;
                    let next_pos =
                        (cur_pos + dy).clamp(0, (valid_shelves.len() - 1) as isize) as usize;
                    self.home_shelf = valid_shelves[next_pos];
                    let len = self.home_row_len(self.home_shelf);
                    self.home_col = if len == 0 {
                        0
                    } else {
                        self.home_col.min(len - 1)
                    };
                    self.reveal_selection(Duration::ZERO);
                    return true;
                }
                if dx != 0 && self.home_shelf == 0 {
                    self.home_hero_btn = self.home_hero_btn.saturating_add_signed(dx).min(3);
                    return true;
                }
                if dx != 0 && self.home_shelf > 0 {
                    let len = self.home_row_len(self.home_shelf);
                    if len > 0 {
                        let next =
                            (self.home_col as isize + dx).clamp(0, (len - 1) as isize) as usize;
                        self.home_col = next;
                        self.reveal_selection(Duration::ZERO);
                        if let Some(id) = self.selected_item_id() {
                            self.send(DaemonReq::Prewarm(id));
                        }
                        return true;
                    }
                }
                false
            }
            Route::Library(lib_id) => {
                let is_yt = self
                    .home
                    .as_ref()
                    .and_then(|h| h.libraries.iter().find(|l| l.id == lib_id))
                    .is_some_and(|l| l.is_youtube);
                let cols = self.compute_lib_cols(is_yt);
                self.lib_cols = cols;
                let len = self.library_items.get(&lib_id).map(Vec::len).unwrap_or(0);
                if len == 0 {
                    return false;
                }
                if self.peek_focus {
                    if !self.peek_visible() || dx < 0 && self.peek_action_btn.is_multiple_of(2) {
                        self.peek_focus = false;
                    } else {
                        // Two rows of two buttons.
                        let step = dx.signum() + 2 * dy.signum();
                        let next = self.peek_action_btn.checked_add_signed(step);
                        let same_row = |n: usize| n / 2 == self.peek_action_btn / 2;
                        if let Some(n) = next.filter(|n| *n < 4 && (dy != 0 || same_row(*n))) {
                            self.peek_action_btn = n;
                        }
                    }
                    return true;
                }
                let cur = self.lib_selected.min(len - 1);
                let row_end = (cur / cols * cols + cols).min(len) - 1;
                let next = if dx > 0 && cur == row_end {
                    if self.peek_visible() {
                        self.peek_focus = true;
                        self.peek_action_btn = 0;
                    }
                    cur
                } else if dx != 0 {
                    cur.saturating_add_signed(dx)
                        .clamp(cur / cols * cols, row_end)
                } else {
                    let last_row = (len - 1) / cols;
                    let row = (cur / cols).saturating_add_signed(dy).min(last_row);
                    if row == cur / cols {
                        cur
                    } else {
                        (row * cols + cur % cols).min(len - 1)
                    }
                };
                self.lib_selected = next;
                self.reveal_selection(Duration::ZERO);
                self.sync_peek_for_selected_library_item();
                true
            }
            Route::Detail(_) => {
                if self.detail.is_none() {
                    return false;
                }
                let eps = self.visible_detail_episodes().len();
                if self.detail_actions_focus {
                    if dx != 0 {
                        self.detail_action_btn =
                            self.detail_action_btn.saturating_add_signed(dx).min(4);
                        return true;
                    }
                    if dy <= 0 || eps == 0 {
                        return false;
                    }
                    self.detail_actions_focus = false;
                } else if dy == 0 {
                    return false;
                } else if eps == 0 || dy < 0 && self.detail_ep_selected == 0 {
                    self.detail_actions_focus = true;
                } else {
                    self.detail_ep_selected = self
                        .detail_ep_selected
                        .saturating_add_signed(dy)
                        .min(eps - 1);
                }
                self.reveal_selection(Duration::ZERO);
                if let Some(id) = self.selected_item_id() {
                    self.send(DaemonReq::Prewarm(id));
                }
                true
            }
            Route::Queue => {
                if self.queue.is_empty() {
                    return false;
                }
                self.queue_selected = (self.queue_selected as isize + dy)
                    .clamp(0, (self.queue.len() - 1) as isize)
                    as usize;
                true
            }
            Route::Downloads => {
                if self.downloads.is_empty() {
                    return false;
                }
                self.downloads_selected = (self.downloads_selected as isize + dy)
                    .clamp(0, (self.downloads.len() - 1) as isize)
                    as usize;
                true
            }
            _ => false,
        }
    }

    pub fn open_selected(&mut self) -> bool {
        let Some(id) = self.selected_item_id() else {
            return false;
        };
        match &self.route {
            Route::Home if self.home_shelf == 0 => match self.home_hero_btn {
                1 => {
                    let hero = self.home.as_ref().and_then(|h| h.hero.as_ref());
                    let series = hero.and_then(|i| i.series_id.clone());
                    self.navigate(Route::Detail(series.unwrap_or(id)));
                }
                2 => self.send(DaemonReq::QueueAdd(id)),
                3 => self.send(DaemonReq::DownloadAdd(id)),
                _ => self.play_item(id, None),
            },
            Route::Library(_) if self.peek_focus && self.peek_visible() => {
                match self.peek_action_btn {
                    0 => self.play_item(id, None),
                    2 => self.send(DaemonReq::QueueAdd(id)),
                    3 => self.send(DaemonReq::DownloadAdd(id)),
                    _ => self.navigate(Route::Detail(id)),
                }
            }
            Route::Home | Route::Library(_) => self.navigate(Route::Detail(id)),
            Route::Detail(_) if self.detail_actions_focus => self.run_detail_action(id),
            Route::Detail(_) | Route::Queue | Route::Downloads => self.play_item(id, None),
            _ => return false,
        }
        true
    }

    fn run_detail_action(&mut self, target_id: String) {
        let Some(item) = self.detail.as_ref().map(|d| &d.item) else {
            return;
        };
        match self.detail_action_btn {
            1 => self.send(DaemonReq::QueueAdd(target_id)),
            2 => self.send(DaemonReq::DownloadAdd(target_id)),
            3 => self.send(DaemonReq::SetPlayed {
                item_id: item.id.clone(),
                played: !item.played,
            }),
            4 => {
                self.dialog = Some(Dialog::Identify {
                    item_id: item.id.clone(),
                    item_type: item.item_type.clone(),
                });
                self.admin_forms.identify_query = TextEdit::new(&item.name);
                self.admin_forms.identify_results.clear();
            }
            _ => self.play_item(target_id, None),
        }
    }

    pub fn arm_chord(&mut self, tx: &mut Tx) {
        let timeout = Duration::from_millis(1500);
        self.chord.arm();
        self.chord_deadline = Some(Instant::now() + timeout);
        tx.wake_after(timeout);
    }

    pub fn expire_chord(&mut self) -> bool {
        self.chord_deadline.is_some_and(|end| end <= Instant::now()) && self.chord.cancel()
    }

    /// Drains async responses from `runefind` and polls live `PlayerEngine` telemetry.
    /// Returns `true` only when visible state changed so Rune rests at 0% CPU when idle.
    pub fn poll(&mut self, tx: &mut Tx) -> bool {
        let mut changed = self.expire_chord();
        if self.toasts.tick(tx.clock(), tx) {
            changed = true;
        }

        // Clicking the filter opens it without going through `focus_library_filter`.
        if self.peek_focus && self.search_bar.open && tx.text_focused() {
            self.peek_focus = false;
            changed = true;
        }

        let blurred = std::mem::take(&mut self.blur_pending);
        if blurred {
            tx.blur();
            changed = true;
        }
        self.drain_scrolls(tx);
        if let Some(text) = self.copy_pending.take() {
            tx.copy(text);
        }
        if let Some(cmd) = self.launch_command.take() {
            self.handle_remote_command(&cmd, tx);
            changed = true;
        }
        while let Ok(shot) = self.captures.1.try_recv() {
            self.finish_capture(shot, tx);
            changed = true;
        }
        self.run_due_refresh(tx);
        if self.route == Route::Settings && self.admin_forms.mal_confirm.tick(tx.clock()) {
            changed = true;
        }
        if matches!(self.route, Route::Admin(_)) {
            let now = tx.clock();
            for map in [
                &mut self.admin_forms.delete_user_confirm,
                &mut self.admin_forms.revoke_key_confirm,
                &mut self.admin_forms.stop_session_confirm,
            ] {
                for state in map.values_mut() {
                    if state.tick(now) {
                        changed = true;
                    }
                }
            }
            let wait = self.last_sessions_fetch.map_or(Duration::ZERO, |at| {
                SESSIONS_EVERY.saturating_sub(at.elapsed())
            });
            if wait.is_zero() {
                self.last_sessions_fetch = Some(Instant::now());
                let poll_tasks = matches!(self.route, Route::Admin(AdminTab::Tasks))
                    && self.admin.as_ref().is_some_and(|a| {
                        a.tasks.iter().any(|t| {
                            t.state.eq_ignore_ascii_case("running")
                                || t.state.eq_ignore_ascii_case("cancelling")
                        })
                    });
                if poll_tasks {
                    self.send(DaemonReq::FetchAdminOverview);
                } else {
                    self.send(DaemonReq::FetchSessions);
                }
                tx.wake_after(SESSIONS_EVERY);
            } else {
                tx.wake_after(wait);
            }
        }

        // Live FTS5 + Seerr search inside `Ctrl+K` Command Palette as user types!
        if self.palette.is_open() {
            let q = self.palette.query().text.trim().to_string();
            if q != self.palette_query_sent {
                self.palette_query_sent = q.clone();
                self.search_local.clear();
                self.search_seerr.clear();
                if q.chars().count() >= 2 {
                    self.send(DaemonReq::Search {
                        query: q,
                        seerr: true,
                    });
                }
                changed = true;
            }
        } else if !self.palette_query_sent.is_empty() {
            self.palette_query_sent.clear();
            self.search_local.clear();
            self.search_seerr.clear();
        }

        // Clear expired fleeting line-rewind HUD banner.
        if let Some((_, at)) = &self.rewind_cue_banner {
            let wait = REWIND_CUE.saturating_sub(at.elapsed());
            if wait.is_zero() {
                self.rewind_cue_banner = None;
                self.rewind_origin_text = None;
                changed = true;
            } else {
                tx.wake_after(wait);
            }
        }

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
                    let mut warm_list = Vec::new();
                    if let Some(ref hero) = h.hero {
                        let hero_w = if self.win_w > 1360.0 {
                            1920u32
                        } else {
                            1280u32
                        };
                        warm_list.push((hero.poster_item_id().to_string(), "Backdrop", hero_w));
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
                    self.replace_home(h);
                    for (id, kind, w) in warm_list {
                        self.request_artwork(&id, kind, w);
                    }
                }
                DaemonResp::LibraryItems { library_id, items } => {
                    let warm: Vec<(String, &'static str, u32)> = items
                        .iter()
                        .take(40)
                        .map(|it| {
                            let (id, kind, w) = crate::views::card_art_spec(it, it.is_youtube);
                            (id.to_string(), kind, w)
                        })
                        .collect();
                    self.library_items.insert(library_id, items);
                    for (id, kind, w) in warm {
                        self.request_artwork(&id, kind, w);
                    }
                    self.sync_peek_for_selected_library_item();
                }
                DaemonResp::Detail(det) => {
                    let id = det.item.poster_item_id().to_string();
                    let hero_w = if self.win_w > 1360.0 {
                        1920u32
                    } else {
                        1280u32
                    };
                    self.request_artwork(&id, "Backdrop", hero_w);
                    self.request_artwork(&id, "Primary", 400);
                    for ep in det.episodes.iter().take(24) {
                        let (eid, kind, w) = crate::views::card_art_spec(ep, true);
                        self.request_artwork(eid, kind, w);
                    }
                    for sim in det.similar.iter().take(8) {
                        let (sid, kind, w) = crate::views::card_art_spec(sim, false);
                        self.request_artwork(sid, kind, w);
                    }
                    // A reply for a page already left must not replace what is showing.
                    let id = det.item.id.as_str();
                    if matches!(&self.route, Route::Detail(open) if open == id) {
                        let first = self.detail.as_ref().is_none_or(|d| d.item.id != id);
                        self.detail = Some(det);
                        if first {
                            self.select_next_episode();
                            if let Route::Detail(id) = self.route.clone()
                                && self.detail_action_history.contains_key(&id)
                            {
                                self.restore_detail_cursor(&id);
                                self.reveal_selection(Duration::from_millis(32));
                                tx.wake_after(Duration::from_millis(32));
                            } else {
                                self.detail_actions_focus = true;
                                self.detail_action_btn = 0;
                            }
                        }
                    } else if self.peek_item_id.as_deref() == Some(id) {
                        self.peek_detail = Some(det);
                    }
                }
                DaemonResp::Person(p) => {
                    if !matches!(&self.route, Route::Person(name) if name == &p.name) {
                        continue;
                    }
                    for it in p.items.iter().take(16) {
                        let (id, kind, w) = crate::views::card_art_spec(it, false);
                        self.request_artwork(id, kind, w);
                    }
                    self.person = Some(p);
                }
                DaemonResp::Studio(p) => {
                    if !matches!(&self.route, Route::Studio(name) if name == &p.name) {
                        continue;
                    }
                    for it in p.items.iter().take(16) {
                        let (id, kind, w) = crate::views::card_art_spec(it, false);
                        self.request_artwork(id, kind, w);
                    }
                    self.studio = Some(p);
                }
                DaemonResp::SearchResults {
                    query,
                    local,
                    seerr,
                } => {
                    if !self.palette.is_open() || query != self.palette_query_sent {
                        continue;
                    }
                    self.search_local = local;
                    self.search_seerr = seerr;
                }
                DaemonResp::PlayFailed { play_gen, reason } => {
                    if play_gen == self.play_gen {
                        self.dismiss_up_next();
                        self.toast("couldn't start playback", Some(reason), tx);
                    }
                }
                DaemonResp::ReadyToPlay {
                    item,
                    decision,
                    segments,
                    start_secs,
                    sub_delay_secs,
                    speed,
                    stream_url,
                    external_subtitles,
                    next_episode,
                    play_gen,
                } => {
                    if play_gen != self.play_gen {
                        continue;
                    }
                    // An automatic advance keeps a docked player docked.
                    let stay_docked = self.advancing_since.take().is_some()
                        && self.route != Route::Player
                        && self.pip_mode;
                    if self.playback.active && self.playback.item_id.as_ref() != Some(&item.id) {
                        self.report_progress(true);
                    }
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
                        self.last_sub_pos = 0;
                        player.send(PlayerCmd::Load(LoadRequest {
                            item_id: item.id.clone(),
                            url: stream_url,
                            title: crate::theme::clean_display_title(&item.name),
                            subtitle_line,
                            series_id: item.series_id.clone(),
                            start_secs,
                            jellyfin_streams: item.streams.clone(),
                            external_subtitles,
                            jellyfin_audio_index: decision.audio_index,
                            jellyfin_sub_index: decision.subtitle_index,
                            jellyfin_secondary_sub_index: decision.secondary_subtitle_index,
                            sub_delay_secs,
                            speed,
                            audio_device_override: self.config.playback.audio_device.clone(),
                        }));
                    }
                    self.up_next_countdown = None;
                    self.up_next_item = next_episode.filter(|next| follows(&item, next));
                    self.active_item = Some(item);
                    self.active_decision = Some(decision);
                    self.active_segments = segments;
                    self.last_skipped_seg_id = None;
                    self.skip_pill_segment = None;
                    self.skip_pill_visible = false;
                    self.scrub_preview_secs = None;
                    self.rewind_cue_banner = None;
                    self.rewind_origin_text = None;
                    self.playback.clip_mark_in = None;
                    self.playback.clip_mark_out = None;
                    self.last_progress_push = Instant::now();
                    self.player_popover = PlayerPopover::None;
                    if !stay_docked {
                        self.pip_mode = false;
                        self.push_history();
                        self.remember_cursor(&Route::Player);
                        self.route = Route::Player;
                        self.touch_hud();
                    }
                }
                DaemonResp::Queue(q) => self.queue = q,
                DaemonResp::Downloads(d) => self.downloads = d,
                DaemonResp::ArtworkFailed(key) => {
                    self.artwork_inflight.remove(&key);
                }
                DaemonResp::ArtworkLoaded {
                    cache_key,
                    image,
                    ambient_tint,
                } => {
                    self.artwork_inflight.remove(&cache_key);
                    if let Some(tint) = ambient_tint {
                        let mut parts = cache_key.split(':');
                        let id = parts.next().unwrap_or_default().to_string();
                        // Backdrops fill the screen, so theirs is the colour to match.
                        if parts.next() == Some("Backdrop") {
                            self.ambient_tints.insert(id, tint);
                        } else {
                            self.ambient_tints.entry(id).or_insert(tint);
                        }
                        self.ambient_tints.insert(cache_key.clone(), tint);
                    }
                    self.artwork.insert(cache_key, image);
                }
                DaemonResp::ClipExported(res) => {
                    if let Some(url) = &res.zipline_url {
                        self.copy_pending = Some(url.clone());
                        tx.wake_after(Duration::ZERO);
                    }
                    let body = res
                        .zipline_url
                        .clone()
                        .unwrap_or_else(|| res.local_path.clone());
                    self.toast("clip exported", Some(body), tx);
                }
                DaemonResp::SyncPlayGroups(g) => {
                    self.syncplay_error = None;
                    self.syncplay_groups = g;
                }
                DaemonResp::SyncPlayFailed(e) => self.syncplay_error = Some(e),
                DaemonResp::RoomFilterResults(items) => {
                    for it in items.iter().take(16) {
                        let (id, kind, w) = crate::views::card_art_spec(it, false);
                        self.request_artwork(id, kind, w);
                    }
                    self.room_results = items;
                }
                DaemonResp::AdminOverview(ov) => self.admin = Some(ov),
                DaemonResp::Sessions(sessions) => {
                    if let Some(admin) = &mut self.admin {
                        admin.transcoding_count =
                            sessions.iter().filter(|s| s.is_transcoding).count();
                        admin.sessions = sessions;
                    }
                }
                DaemonResp::ItemUpdated(id) => {
                    // Syncs announce items in bursts. Refresh once after they settle.
                    self.refresh_ids.insert(id);
                    let due = Duration::from_millis(400);
                    self.refresh_due.get_or_insert_with(|| Instant::now() + due);
                    tx.wake_after(due);
                }
                DaemonResp::AdminLogContent { name, content } => {
                    if self.admin_forms.log_requested.is_none()
                        || self.admin_forms.log_requested.as_deref() == Some(name.as_str())
                    {
                        self.admin_forms.selected_log = Some(name);
                        self.admin_forms.log_content = content;
                    }
                }
                DaemonResp::AdminIdentifyResults(r) => {
                    self.admin_forms.identify_results = r;
                }
                DaemonResp::RemoteCommand(cmd) => self.handle_remote_command(&cmd, tx),
                DaemonResp::Toast { title, body, .. } => self.toast(title, body, tx),
            }
        }

        if self.collection_restore {
            if blurred {
                // Focus asked for alongside a blur could lose to it.
                tx.wake_after(Duration::ZERO);
            } else {
                changed |= self.restore_collection_focus(tx);
            }
        }

        if let Some(ref engine) = self.player {
            let mut snap = engine.snapshot();
            snap.pip_mode = self.pip_mode;
            snap.clip_mark_in = self.playback.clip_mark_in;
            snap.clip_mark_out = self.playback.clip_mark_out;
            // Nothing is ours to show before a load or after a stop, whatever mpv last said.
            snap.active &= self.active_item.is_some();
            let current = self
                .active_item
                .as_ref()
                .is_some_and(|i| snap.item_id.as_deref() == Some(&i.id));
            let devs = engine.list_audio_devices();
            let same_devices = devs.len() == self.audio_devices.len()
                && devs
                    .iter()
                    .zip(&self.audio_devices)
                    .all(|(a, b)| a.name == b.name && a.description == b.description);
            if !devs.is_empty() && !same_devices {
                changed = true;
                self.audio_devices = devs.clone();
                self.send(DaemonReq::PushAudioDevices(devs));
            }

            if snap.active
                && current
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

            let old = &self.playback;
            let switched = snap.active != old.active
                || snap.item_id != old.item_id
                || snap.audio_index != old.audio_index
                || snap.subtitle_index != old.subtitle_index
                || snap.secondary_subtitle_index != old.secondary_subtitle_index;
            // Without controls on screen only whole seconds matter.
            let fine = self.pip_mode || (self.route == Route::Player && self.hud_visible);
            changed |= switched || snapshot_changed(old, &snap, fine, self.stats_for_nerds);
            if switched
                || snap.active && self.last_state_push.elapsed() >= Duration::from_millis(500)
            {
                self.last_state_push = Instant::now();
                self.send(DaemonReq::PushPlaybackState(snap.clone()));
            }
            // Replace the cue with the line playback landed on, once mpv shows it.
            if let (Some(origin), Some((cue, _))) =
                (&self.rewind_origin_text, &mut self.rewind_cue_banner)
                && !snap.active_sub_text.trim().is_empty()
                && snap.active_sub_text != *origin
            {
                *cue = snap.active_sub_text.replace('\n', " ");
                self.rewind_origin_text = None;
                changed = true;
            }
            self.playback = snap;

            if self.playback.active
                && current
                && self.last_progress_push.elapsed() >= Duration::from_secs(10)
            {
                self.last_progress_push = Instant::now();
                self.report_progress(false);
            }
            let before = up_next_label(&self.up_next_countdown);
            self.tick_up_next(tx);
            changed |= before != up_next_label(&self.up_next_countdown);

            // Pauses, track switches and failed loads bring no video frame to wake this poll.
            if self.active_item.is_some() {
                tx.wake_after(Duration::from_millis(120));
            }
        }

        if self.route == Route::Player
            && self.playback.active
            && !self.playback.paused
            && self.dialog.is_none()
            && self.player_popover == PlayerPopover::None
            && !self.palette.is_open()
            && self.scrub_preview_secs.is_none()
            && self.hud_visible
        {
            let wait = HUD_IDLE.saturating_sub(self.hud_last_touch.elapsed());
            if wait.is_zero() {
                self.hud_visible = false;
                changed = true;
            } else {
                tx.wake_after(wait);
            }
        }

        // Skip Intro / Credits pill: show for 5s on entering a segment, fade when idle,
        // and reappear whenever the cursor moves or HUD shows while still inside the segment.
        if self.route == Route::Player && self.playback.active {
            let hud_active = self.hud_visible
                || self.playback.paused
                || self.dialog.is_some()
                || self.player_popover != PlayerPopover::None
                || self.palette.is_open()
                || self.scrub_preview_secs.is_some();
            if let Some(seg) = self.active_segment_at(self.playback.position_secs) {
                let key = format!("{}:{:.1}", seg.kind, seg.start_secs);
                let is_new =
                    self.skip_pill_segment.as_ref().map(|(k, _)| k.as_str()) != Some(key.as_str());
                if is_new {
                    self.skip_pill_segment = Some((key, Instant::now()));
                    self.skip_pill_visible = true;
                    changed = true;
                    tx.wake_after(SKIP_PILL_IDLE);
                } else if hud_active {
                    if !self.skip_pill_visible {
                        self.skip_pill_visible = true;
                        changed = true;
                    }
                    if let Some((_, shown_at)) = &mut self.skip_pill_segment {
                        *shown_at = Instant::now();
                    }
                } else if let Some((_, shown_at)) = &self.skip_pill_segment {
                    let wait = SKIP_PILL_IDLE.saturating_sub(shown_at.elapsed());
                    if wait.is_zero() {
                        if self.skip_pill_visible {
                            self.skip_pill_visible = false;
                            changed = true;
                        }
                    } else {
                        if !self.skip_pill_visible {
                            self.skip_pill_visible = true;
                            changed = true;
                        }
                        tx.wake_after(wait);
                    }
                }
            } else if self.skip_pill_segment.is_some() || self.skip_pill_visible {
                self.skip_pill_segment = None;
                self.skip_pill_visible = false;
                changed = true;
            }
        } else if self.skip_pill_segment.is_some() || self.skip_pill_visible {
            self.skip_pill_segment = None;
            self.skip_pill_visible = false;
            changed = true;
        }

        // Queue the first position directly behind Load, before telemetry goes active.
        if (self.playback.active || self.last_sub_pos == 0)
            && let Some(player) = &self.player
        {
            let desired = self.subtitle_position();
            if desired != self.last_sub_pos {
                player.send(PlayerCmd::SetSubPos(desired));
                self.last_sub_pos = desired;
            }
        }
        changed
    }

    fn subtitle_position(&self) -> i32 {
        // Match view_fullscreen: stats alone can remain after the transport fades.
        let transport = self.hud_visible
            || self.playback.paused
            || self.player_popover != PlayerPopover::None
            || self.scrub_preview_secs.is_some();
        if self.route != Route::Player || !transport {
            100
        } else if self.win_h < 620.0 {
            78
        } else if self.win_h < 820.0 {
            84
        } else {
            88
        }
    }

    /// Takes a refreshed Home while keeping the cursor on the same item where it survives.
    fn replace_home(&mut self, home: HomePayload) {
        if self.home_shelf == HOME_QUEUE {
            let selected = self
                .home
                .as_ref()
                .and_then(|h| h.queue.get(self.home_col))
                .map(|q| q.id);
            self.home_col = home
                .queue
                .iter()
                .take(6)
                .position(|q| Some(q.id) == selected)
                .unwrap_or(0);
            if home.queue.is_empty() {
                self.home_shelf = 0;
            }
            self.home = Some(home);
            return;
        }
        let selected = self
            .home_shelf_items(self.home_shelf)
            .get(self.home_col)
            .map(|i| i.id.clone());
        self.home = Some(home);
        if self.home_shelf == 0 {
            return;
        }
        let items = self.home_shelf_items(self.home_shelf);
        if items.is_empty() {
            self.home_shelf = 0;
            self.home_col = 0;
            return;
        }
        let kept = items.iter().position(|i| Some(&i.id) == selected.as_ref());
        self.home_col = kept.unwrap_or(self.home_col.min(items.len() - 1));
    }

    fn run_due_refresh(&mut self, tx: &mut Tx) {
        let Some(due) = self.refresh_due else {
            return;
        };
        let wait = due.saturating_duration_since(Instant::now());
        if !wait.is_zero() {
            tx.wake_after(wait);
            return;
        }
        self.refresh_due = None;
        let ids = std::mem::take(&mut self.refresh_ids);
        self.send(DaemonReq::FetchHome);
        let touches = |d: &ItemDetailPayload| {
            ids.contains(&d.item.id) || d.episodes.iter().any(|e| ids.contains(&e.id))
        };
        match &self.route {
            Route::Detail(id) if self.detail.as_ref().is_some_and(touches) => {
                self.send(DaemonReq::FetchDetail(id.clone()));
            }
            Route::Library(id)
                if self
                    .library_items
                    .get(id)
                    .is_some_and(|v| v.iter().any(|i| ids.contains(&i.id))) =>
            {
                self.send(DaemonReq::FetchLibrary {
                    library_id: id.clone(),
                    unwatched: self.library_unwatched,
                    sort: self.library_sort.clone(),
                    filter: self.search_bar.query().to_string(),
                });
                if self.peek_detail.as_ref().is_some_and(touches)
                    && let Some(peek) = &self.peek_item_id
                {
                    self.send(DaemonReq::FetchDetail(peek.clone()));
                }
            }
            _ => {}
        }
    }

    /// Saves the current frame under Pictures, optionally uploading it. The result arrives as a
    /// toast, with an uploaded link copied to the clipboard.
    pub fn take_screenshot(&mut self, with_subs: bool, upload_zipline: bool, tx: &mut Tx) {
        if self.player.is_none() || !self.playback.active {
            self.toast("nothing is playing to capture", None, tx);
            return;
        }
        let dir = runefin_core::config::home_dir().join("Pictures/Runefin");
        if std::fs::create_dir_all(&dir).is_err() {
            self.toast("couldn't create the screenshot folder", None, tx);
            return;
        }
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S%3f");
        let path = dir.join(format!("runefin-{stamp}.png"));
        if let Some(player) = &self.player {
            player.send(PlayerCmd::Screenshot {
                path: path.display().to_string(),
                with_subs,
            });
        }
        let zipline = upload_zipline.then(|| {
            let cmd = self.config.ecosystem.zipline_cmd.clone();
            cmd.unwrap_or_else(|| "zipline".into())
        });
        let done = self.captures.0.clone();
        let waker = self.waker.clone();
        std::thread::spawn(move || {
            let _ = done.send(finish_screenshot(path, zipline.as_deref()));
            if let Some(wake) = waker {
                wake();
            }
        });
    }

    fn finish_capture(&mut self, shot: Capture, tx: &mut Tx) {
        let path = shot.path.display().to_string();
        match (shot.url, shot.error) {
            (Some(url), _) => {
                self.copy_pending = Some(url.clone());
                tx.wake_after(Duration::ZERO);
                self.toast("screenshot uploaded, link copied", Some(url), tx);
            }
            (None, Some(error)) => self.toast(error, Some(path), tx),
            (None, None) => self.toast("screenshot saved", Some(path), tx),
        }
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

    pub fn trigger_line_rewind(&mut self) {
        self.touch_hud();
        if let Some(ref pl) = self.player {
            pl.send(PlayerCmd::SubSeek(-1));
        }
        // The text on screen is the line being left, so wait for the one playback lands on.
        self.rewind_origin_text = Some(self.playback.active_sub_text.clone());
        self.rewind_cue_banner = Some(("previous line".into(), Instant::now()));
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
                    self.prepare_play(
                        id.to_string(),
                        cmd["start_secs"].as_f64(),
                        cmd["audio_index"].as_i64().map(|v| v as i32),
                        cmd["subtitle_index"].as_i64().map(|v| v as i32),
                    );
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
            "stop" => self.stop_playback(),
            // The queue comes first, then the series.
            "next" => {
                if !self.queue.is_empty() || !self.advance() {
                    self.send(DaemonReq::QueuePopAndPlay);
                }
            }
            "screenshot" => self.take_screenshot(
                cmd["with_subs"].as_bool().unwrap_or(false),
                cmd["upload_zipline"].as_bool().unwrap_or(false),
                tx,
            ),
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

    fn stop_playback_only(&mut self) {
        self.play_gen += 1;
        self.advancing_since = None;
        if self.playback.active {
            self.report_progress(true);
        }
        if let Some(ref p) = self.player {
            p.send(PlayerCmd::StopPlayback);
        }
        self.pip_mode = false;
        self.player_popover = PlayerPopover::None;
        self.scrub_preview_secs = None;
        self.rewind_cue_banner = None;
        self.rewind_origin_text = None;
        self.skip_pill_segment = None;
        self.skip_pill_visible = false;
        self.up_next_countdown = None;
        self.up_next_item = None;
        self.active_item = None;
        self.active_decision = None;
        self.active_segments.clear();
        self.playback.active = false;
        self.playback.clip_mark_in = None;
        self.playback.clip_mark_out = None;
        // The next poll sees no change to push, so tell the daemon here.
        self.send(DaemonReq::PushPlaybackState(self.playback.clone()));
    }

    pub fn stop_playback(&mut self) {
        self.stop_playback_only();
        if self.route == Route::Player {
            self.go_back();
        }
    }
}

/// Whether `next` continues `current`. Specials do not lead into a season, and a second file of
/// the same episode is not a new one.
fn follows(current: &MediaItem, next: &MediaItem) -> bool {
    let special = |i: &MediaItem| i.season_number == Some(0);
    let code = current.episode_code();
    current.item_type == "Episode"
        && next.id != current.id
        && special(current) == special(next)
        && (code.is_none() || next.episode_code() != code)
}

/// What the card shows, so a commit happens once per displayed second.
fn up_next_label(card: &Option<(MediaItem, f64, bool)>) -> Option<(String, i64, bool)> {
    card.as_ref()
        .map(|(item, secs, auto)| (item.id.clone(), secs.ceil() as i64, *auto))
}

fn snapshot_changed(a: &PlaybackSnapshot, b: &PlaybackSnapshot, fine: bool, stats: bool) -> bool {
    let tick = |secs: f64| (secs * if fine { 4.0 } else { 1.0 }) as i64;
    a.load_gen != b.load_gen
        || tick(a.position_secs) != tick(b.position_secs)
        || a.duration_secs != b.duration_secs
        || a.paused != b.paused
        || a.buffering != b.buffering
        || a.eof_reached != b.eof_reached
        || a.cache_ahead_secs as i64 != b.cache_ahead_secs as i64
        || a.speed != b.speed
        || a.volume != b.volume
        || a.muted != b.muted
        || a.sub_delay_secs != b.sub_delay_secs
        || a.audio_device != b.audio_device
        || a.backend != b.backend
        || a.hwdec != b.hwdec
        || a.active_audio_jf_index != b.active_audio_jf_index
        || a.active_sub_jf_index != b.active_sub_jf_index
        || a.tracks != b.tracks
        || stats && (a.stats != b.stats || a.gpu_pass_us != b.gpu_pass_us)
}

/// Waits for mpv to finish writing `path`, then uploads it if asked.
fn finish_screenshot(path: PathBuf, zipline: Option<&str>) -> Capture {
    let size = |p: &Path| std::fs::metadata(p).map_or(0, |m| m.len());
    let started = Instant::now();
    let mut last = 0;
    loop {
        std::thread::sleep(Duration::from_millis(100));
        let now = size(&path);
        if now > 0 && now == last {
            break;
        }
        last = now;
        if started.elapsed() >= Duration::from_secs(10) {
            return Capture {
                path,
                url: None,
                error: Some("screenshot failed"),
            };
        }
    }
    let Some(bin) = zipline else {
        return Capture {
            path,
            url: None,
            error: None,
        };
    };
    let url = std::process::Command::new(bin)
        .arg(&path)
        .stdin(std::process::Stdio::null())
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .filter(|url| !url.is_empty());
    let error = url
        .is_none()
        .then_some("screenshot saved, but the upload failed");
    Capture { path, url, error }
}

/// Turns a `runefin://` link into the command the CLI would send for it. Anything else is `None`.
fn parse_deeplink(uri: &str) -> Option<serde_json::Value> {
    let rest = uri.strip_prefix("runefin://")?;
    if rest.trim_end_matches('/') == "admin" {
        return Some(serde_json::json!({ "cmd": "navigate", "route": "admin" }));
    }
    let (host, path) = rest.split_once('/')?;
    let (raw, at) = match path.split_once('?') {
        Some((raw, query)) => {
            let secs: f64 = query.strip_prefix("at=")?.parse().ok()?;
            (
                raw,
                Some(secs).filter(|s| s.is_finite() && *s >= 0.0)?.into(),
            )
        }
        None => (path, None::<f64>),
    };
    let id = urlencoding::decode(raw).ok()?;
    if matches!(id.trim(), "" | "." | "..")
        || id.contains(['/', '\\', '#', '?'])
        || id.contains(char::is_control)
    {
        return None;
    }
    match host {
        "play" => Some(serde_json::json!({ "cmd": "play", "item_id": id, "start_secs": at })),
        "item" if at.is_none() => {
            Some(serde_json::json!({ "cmd": "navigate", "route": "detail", "item_id": id }))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn connected() -> (App, mpsc::Receiver<DaemonReq>, mpsc::Sender<DaemonResp>) {
        let mut app = App::new();
        let (tx, requests) = mpsc::channel();
        let (responses, rx) = mpsc::channel();
        app.bridge = Some(DaemonBridge {
            tx,
            rx,
            base_url: String::new(),
        });
        (app, requests, responses)
    }

    #[test]
    fn progress_never_uses_mpv_ids() {
        let (mut app, requests, _) = connected();
        app.playback.item_id = Some("episode".into());
        app.playback.audio_index = Some(1);
        app.playback.subtitle_index = Some(4);
        app.playback.active_audio_jf_index = Some(5);
        app.playback.active_sub_jf_index = Some(2);
        app.report_progress(false);
        assert!(matches!(
            requests.try_recv(),
            Ok(DaemonReq::ReportProgress {
                audio_index: Some(5),
                subtitle_index: Some(2),
                ..
            })
        ));
    }

    #[test]
    fn admin_polls_sessions_only_and_stops_on_exit() {
        let (mut app, requests, _) = connected();
        let mut tx = Tx::default();
        app.route = Route::Admin(AdminTab::Users);
        app.poll(&mut tx);
        app.poll(&mut tx);
        assert!(matches!(requests.try_recv(), Ok(DaemonReq::FetchSessions)));
        assert!(requests.try_recv().is_err());
        app.last_sessions_fetch = Some(Instant::now() - SESSIONS_EVERY);
        app.poll(&mut tx);
        assert!(matches!(requests.try_recv(), Ok(DaemonReq::FetchSessions)));
        app.route = Route::Home;
        app.last_sessions_fetch = Some(Instant::now() - SESSIONS_EVERY);
        app.poll(&mut tx);
        assert!(requests.try_recv().is_err());
    }

    #[test]
    fn search_replies_cannot_replace_newer_results() {
        let (mut app, _, responses) = connected();
        app.palette.open();
        app.palette.set_query("second");
        for query in ["second", "first"] {
            responses
                .send(DaemonResp::SearchResults {
                    query: query.into(),
                    local: vec![MediaItem {
                        id: query.into(),
                        ..Default::default()
                    }],
                    seerr: vec![],
                })
                .unwrap();
        }
        app.poll(&mut Tx::default());
        assert_eq!(app.search_local[0].id, "second");
        app.palette.set_query("third");
        app.poll(&mut Tx::default());
        assert!(app.search_local.is_empty());
    }

    #[test]
    fn back_never_loops_and_ends_at_home() {
        let mut app = App::new();
        for route in [
            Route::Library("m".into()),
            Route::Detail("a".into()),
            Route::Person("p".into()),
            Route::Player,
            Route::Detail("b".into()),
        ] {
            app.navigate(route);
        }
        let mut seen = Vec::new();
        for _ in 0..6 {
            app.go_back();
            seen.push(app.route.clone());
        }
        assert_eq!(
            seen,
            [
                Route::Person("p".into()),
                Route::Detail("a".into()),
                Route::Library("m".into()),
                Route::Home,
                Route::Home,
                Route::Home,
            ]
        );
    }

    fn titles(ids: &[&str]) -> Vec<MediaItem> {
        ids.iter()
            .map(|id| MediaItem {
                id: (*id).into(),
                name: (*id).into(),
                item_type: "Movie".into(),
                ..Default::default()
            })
            .collect()
    }

    fn page(id: &str, episodes: Vec<MediaItem>) -> ItemDetailPayload {
        ItemDetailPayload {
            item: titles(&[id]).remove(0),
            seasons: Vec::new(),
            episodes,
            next_episode: None,
            track_decision: None,
            similar: Vec::new(),
        }
    }

    fn polled(app: App) -> rune::Runtime<App> {
        let size = (app.win_w, app.win_h);
        let mut rt = rune::Runtime::new(app, crate::view, size, rune::Env::new(true, 1.0));
        rt.poll = Some(|s, _, tx| s.poll(tx));
        rt
    }

    #[test]
    fn toasts_expire_without_input() {
        let mut rt = polled(App::new());
        rt.update(|s, tx| s.toast("saved", None, tx));
        for _ in 0..30 {
            rt.frame(0.1);
        }
        assert!(!rt.state.toasts.is_empty(), "gone after 3 s");
        for _ in 0..20 {
            rt.frame(0.1);
        }
        assert!(rt.state.toasts.is_empty(), "still open after 5 s");
    }

    #[test]
    fn starting_playback_is_silent_and_keeps_the_library_cursor() {
        let (mut app, _requests, responses) = connected();
        let library = Route::Library("m".into());
        app.navigate(library.clone());
        app.library_items.insert("m".into(), titles(&["a", "b"]));
        app.lib_selected = 1;
        app.play_item("b".into(), None);
        responses
            .send(DaemonResp::ReadyToPlay {
                item: titles(&["b"]).remove(0),
                decision: TrackDecision {
                    item_id: "b".into(),
                    series_id: None,
                    audio_index: None,
                    subtitle_index: None,
                    secondary_subtitle_index: None,
                    reason: "heuristic".into(),
                    source: "heuristic".into(),
                    confidence: 1.0,
                    stream_signature: String::new(),
                },
                segments: Vec::new(),
                start_secs: 0.0,
                sub_delay_secs: 0.0,
                speed: 1.0,
                stream_url: String::new(),
                external_subtitles: Vec::new(),
                next_episode: None,
                play_gen: app.play_gen,
            })
            .unwrap();
        app.poll(&mut Tx::default());
        assert_eq!(app.route, Route::Player);
        assert!(app.toasts.is_empty());
        app.stop_playback();
        assert_eq!((app.route, app.lib_selected), (library, 1));

        let (mut app, _requests, responses) = connected();
        responses
            .send(DaemonResp::PlayFailed {
                play_gen: app.play_gen,
                reason: "no file".into(),
            })
            .unwrap();
        app.poll(&mut Tx::default());
        assert_eq!(app.toasts.len(), 1, "failures still show");
    }

    #[test]
    fn filter_takes_focus_from_peek_and_escape_clears_it() {
        let (mut app, requests, _responses) = connected();
        let mut tx = Tx::default();
        app.navigate(Route::Library("m".into()));
        app.library_items.insert("m".into(), titles(&["a", "b"]));
        app.peek_focus = true;
        app.focus_library_filter(&mut tx);
        assert!(!app.peek_focus && app.search_bar.open);

        // Enter commits the filter, then the keyboard goes back into Peek.
        app.search_bar.open = false;
        app.search_bar.edit = TextEdit::new("blade");
        app.peek_focus = true;
        app.lib_selected = 1;
        requests.try_iter().for_each(drop);
        assert!(crate::step_back(&mut app, &mut tx));
        assert!(!app.search_bar.is_active() && !app.peek_focus);
        assert_eq!(app.route, Route::Library("m".into()));
        assert!(matches!(
            requests.try_recv(),
            Ok(DaemonReq::FetchLibrary { filter, .. }) if filter.is_empty()
        ));
    }

    #[test]
    fn nested_back_restores_each_page() {
        let (mut app, _requests, responses) = connected();
        let mut tx = Tx::default();
        let person = |name: &str, ids: &[&str]| PersonPayload {
            name: name.into(),
            items: titles(ids),
        };
        let episodes = || {
            let mut eps = titles(&["e1", "e2", "e3"]);
            for (ep, season) in eps.iter_mut().zip([1, 2, 2]) {
                ep.season_number = Some(season);
            }
            eps
        };
        app.navigate(Route::Detail("a".into()));
        app.detail = Some(page("a", episodes()));
        app.detail_action_btn = 1;
        app.detail_actions_focus = false;
        app.detail_season = 1;
        app.detail_ep_selected = 1;
        app.navigate(Route::Person("p".into()));
        app.person = Some(person("p", &["x", "y", "b"]));
        app.remember_collection_cursor(1);
        // Opening a card by pointer moves the cursor to it.
        app.navigate(Route::Detail("b".into()));
        app.detail = Some(page("b", Vec::new()));
        app.detail_action_btn = 2;
        app.navigate(Route::Person("q".into()));
        app.person = Some(person("q", &["z"]));
        assert_eq!(app.collection_cursors["person:p"], 2);

        app.go_back();
        assert_eq!(app.route, Route::Detail("b".into()));
        assert_eq!(app.detail_action_btn, 2);

        app.go_back();
        assert!(
            app.blur_pending,
            "clear the previous page before restoring the card"
        );
        assert!(app.collection_restore);
        app.poll(&mut tx);
        app.poll(&mut tx);
        assert!(app.collection_restore, "waits for the page to load");
        responses
            .send(DaemonResp::Person(person("p", &["x", "y", "b"])))
            .unwrap();
        app.poll(&mut tx);
        assert!(!app.collection_restore);
        assert!(
            app.scroll_reveals
                .iter()
                .any(|r| r.target == "person-card-b")
        );

        app.go_back();
        assert!(app.detail.is_none());
        responses
            .send(DaemonResp::Detail(page("a", episodes())))
            .unwrap();
        app.poll(&mut tx);
        assert_eq!(
            (app.detail_action_btn, app.detail_actions_focus),
            (1, false)
        );
        assert_eq!(app.selected_item_id().as_deref(), Some("e3"));

        // A fresh visit starts over.
        app.navigate(Route::Home);
        app.navigate(Route::Detail("a".into()));
        assert_eq!((app.detail_action_btn, app.detail_actions_focus), (0, true));
    }

    #[test]
    fn back_focuses_the_card_that_was_open() {
        let mut app = App::new();
        app.navigate(Route::Person("p".into()));
        app.person = Some(PersonPayload {
            name: "p".into(),
            items: titles(&["x", "y"]),
        });
        app.navigate(Route::Detail("y".into()));
        let mut rt = polled(app);
        for _ in 0..5 {
            rt.frame(1.0 / 60.0);
        }
        rt.update(|s, _| s.go_back());
        for _ in 0..30 {
            rt.frame(1.0 / 60.0);
        }
        let focused = Rc::new(Cell::new(false));
        let seen = focused.clone();
        rt.update(move |_, tx| seen.set(tx.focused() == Some("person-card-y")));
        assert!(focused.get());
        rt.key(rune::KeyEvent {
            key: rune::Key::Enter,
            mods: rune::Mods::default(),
        });
        for _ in 0..4 {
            rt.frame(1.0 / 60.0);
        }
        assert_eq!(rt.state.route, Route::Detail("y".into()));
    }

    #[test]
    fn collection_columns_ignore_peek() {
        let mut app = App::new();
        app.win_w = 1360.0;
        app.sidebar.open = true;
        app.sidebar.width = 232.0;
        app.peek_open = true;
        app.route = Route::Library("m".into());
        assert_eq!(app.compute_lib_cols(false), 4);
        for route in [Route::Person("p".into()), Route::Studio("s".into())] {
            app.route = route;
            assert_eq!(app.compute_lib_cols(false), 6);
        }
        app.win_w = 1039.0;
        assert!(!app.can_dock_peek());
        app.win_w = 1040.0;
        assert!(app.can_dock_peek());
        // The compact shell has no sidebar column.
        app.win_w = 839.0;
        let open = app.compute_lib_cols(false);
        app.sidebar.open = false;
        assert_eq!(app.compute_lib_cols(false), open);
    }

    #[test]
    fn subtitles_follow_the_transport_and_window_height() {
        let mut app = App::new();
        assert_eq!(app.last_sub_pos, 100);
        app.navigate(Route::Player);
        app.playback.paused = false;
        for (height, position) in [(520., 78), (620., 84), (820., 88)] {
            app.win_h = height;
            assert_eq!(app.subtitle_position(), position);
        }
        app.win_h = 520.;
        app.stats_for_nerds = true;
        assert_eq!(app.subtitle_position(), 78);
        app.hud_visible = false;
        assert_eq!(app.subtitle_position(), 100);
        app.player_popover = PlayerPopover::Tracks;
        assert_eq!(app.subtitle_position(), 78);
        app.navigate(Route::Home);
        assert_eq!(app.subtitle_position(), 100);
    }

    #[test]
    fn syncplay_failure_is_distinct_from_an_empty_retry() {
        let (mut app, _requests, responses) = connected();
        let mut tx = Tx::default();
        app.navigate(Route::SyncPlay);
        responses
            .send(DaemonResp::SyncPlayFailed("502 Bad Gateway".into()))
            .unwrap();
        app.poll(&mut tx);
        assert_eq!(app.syncplay_error.as_deref(), Some("502 Bad Gateway"));
        responses.send(DaemonResp::SyncPlayGroups(vec![])).unwrap();
        app.poll(&mut tx);
        assert!(app.syncplay_error.is_none() && app.syncplay_groups.is_empty());
    }

    #[test]
    fn syncplay_loads_users_only_when_missing() {
        let (mut app, requests, _responses) = connected();
        app.navigate(Route::SyncPlay);
        let asked = |r: &DaemonReq| matches!(r, DaemonReq::FetchAdminOverview);
        assert!(requests.try_iter().any(|r| asked(&r)));
        app.navigate(Route::Home);
        app.admin = Some(AdminOverview {
            server: Default::default(),
            sessions: Vec::new(),
            transcoding_count: 0,
            libraries: Vec::new(),
            users: Vec::new(),
            tasks: Vec::new(),
            plugins: Vec::new(),
            api_keys: Vec::new(),
            logs: Vec::new(),
        });
        app.navigate(Route::SyncPlay);
        assert!(!requests.try_iter().any(|r| asked(&r)));
    }

    #[test]
    fn newer_intent_invalidates_older_play() {
        let mut app = App::new();
        app.play_item("a".into(), None);
        let first = app.play_gen;
        app.navigate(Route::Queue);
        assert!(app.play_gen > first);
        let second = app.play_gen;
        app.stop_playback();
        assert!(app.play_gen > second);
    }

    #[test]
    fn shelf_reveal_keeps_the_gutter() {
        // Twelve 264 pt cards, 16 pt gaps and 28 pt gutters in an 1100 pt viewport.
        let x = |col: usize, from: f32| {
            let left = 28.0 + 280.0 * col as f32;
            reveal_offset(from, (left, 264.0), (1100.0, 2300.0), (28.0, 28.0), false)
        };
        assert_eq!([x(0, 0.0), x(2, 0.0), x(3, 0.0)], [0.0, 0.0, 60.0]);
        assert_eq!(x(11, 60.0), 2300.0);
        assert_eq!(x(1, 2300.0), 280.0);
        assert_eq!(x(0, 280.0), 0.0);
    }

    #[test]
    fn first_column_targets_zero() {
        let mut app = App::new();
        app.home = Some(HomePayload {
            hero: None,
            continue_watching: vec![
                MediaItem {
                    id: "a".into(),
                    ..Default::default()
                },
                MediaItem {
                    id: "b".into(),
                    ..Default::default()
                },
            ],
            next_up: Vec::new(),
            recently_added: Vec::new(),
            queue: Vec::new(),
            libraries: Vec::new(),
            last_sync_epoch_ms: 0,
            offline_mode: false,
        });
        app.home_shelf = 1;
        assert!(app.move_selection(1, 0));
        assert!(app.scroll_reveals.iter().any(|r| r.horizontal));
        assert!(app.move_selection(-1, 0));
        assert!(!app.scroll_reveals.iter().any(|r| r.horizontal));
        let home = "shelf-scroll-continue-watching".to_string();
        assert_eq!(app.scroll_target_pending, Some((home, 0.0, 0.0)));
    }

    #[test]
    fn home_shelf_glides_and_restores_its_gutter() {
        let size = (1100.0, 700.0);
        let mut app = App::new();
        app.sidebar.open = false;
        let shelf = |prefix: &str| -> Vec<MediaItem> {
            (0..12)
                .map(|i| MediaItem {
                    id: format!("{prefix}{i}"),
                    name: format!("Title {i}"),
                    item_type: "Movie".into(),
                    ..Default::default()
                })
                .collect()
        };
        app.home = Some(HomePayload {
            hero: Some(shelf("h").remove(0)),
            continue_watching: shelf("c"),
            next_up: shelf("n"),
            recently_added: shelf("r"),
            queue: Vec::new(),
            libraries: Vec::new(),
            last_sync_epoch_ms: 0,
            offline_mode: false,
        });
        // Not `headless_runtime`: every scroll glide lands at once there, even in a bare view.
        let mut rt = rune::Runtime::new(app, crate::view, size, rune::Env::new(true, 1.0));
        rt.poll = Some(|s, _, tx| s.poll(tx));
        fn run(rt: &mut rune::Runtime<App>, frames: usize) {
            for _ in 0..frames {
                rt.frame(1.0 / 120.0);
            }
        }
        // Left edge, right edge and top of an element.
        let edges = |rt: &rune::Runtime<App>, key: &str| {
            let all = rt.elements();
            let [x, y, w, _] = all
                .iter()
                .find(|e| e.key.as_deref() == Some(key))
                .unwrap_or_else(|| panic!("{key} is not mounted"))
                .rect;
            [x, x + w, y]
        };
        let strip = "shelf-scroll-next-up";
        run(&mut rt, 5);
        rt.update(|s, _| {
            s.move_selection(0, 1);
            s.move_selection(0, 1);
        });
        run(&mut rt, 300);
        assert_eq!(rt.state.home_shelf, 2);
        let home_top = edges(&rt, "home-scroll")[2];
        assert!((edges(&rt, "shelf-next-up")[2] - home_top - 30.0).abs() < 1.0);
        let gutter =
            |rt: &rune::Runtime<App>| edges(rt, "next-up-card-n0")[0] - edges(rt, strip)[0];
        let rest = gutter(&rt);
        assert!((rest - 28.0).abs() < 0.5, "resting gutter {rest}");

        for _ in 0..11 {
            rt.update(|s, _| {
                s.move_selection(1, 0);
            });
            run(&mut rt, 6);
        }
        run(&mut rt, 300);
        let trailing = edges(&rt, strip)[1] - edges(&rt, "next-up-card-n11")[1];
        assert!((trailing - 28.0).abs() < 1.0, "trailing gutter {trailing}");

        for _ in 0..11 {
            rt.update(|s, _| {
                s.move_selection(-1, 0);
            });
        }
        run(&mut rt, 4);
        let moving = gutter(&rt);
        assert!(moving < 0.0, "should still be gliding, at {moving}");
        run(&mut rt, 300);
        assert!((gutter(&rt) - rest).abs() < 0.5, "gutter {}", gutter(&rt));
    }

    #[test]
    fn up_next_waits_for_the_end_and_can_be_dismissed() {
        let episode = |id: &str, season, number| MediaItem {
            id: id.into(),
            item_type: "Episode".into(),
            season_number: Some(season),
            episode_number: Some(number),
            ..Default::default()
        };
        let current = episode("e1", 1, 1);
        assert!(follows(&current, &episode("e2", 1, 2)));
        assert!(!follows(&current, &episode("e1-copy", 1, 1)));
        assert!(!follows(&episode("sp", 0, 9), &current));

        let mut app = App::new();
        let mut tx = Tx::default();
        app.active_item = Some(current);
        app.up_next_item = Some(episode("e2", 1, 2));
        app.playback.active = true;
        app.playback.item_id = Some("e1".into());
        app.playback.duration_secs = 1400.0;
        app.playback.position_secs = 1300.0;
        app.tick_up_next(&mut tx);
        assert!(app.up_next_countdown.is_none());

        app.playback.position_secs = 1390.0;
        app.tick_up_next(&mut tx);
        assert!(matches!(app.up_next_countdown, Some((_, s, true)) if s == 10.0));

        app.playback.eof_reached = true;
        app.playback.paused = true;
        let before = app.play_gen;
        app.tick_up_next(&mut tx);
        app.tick_up_next(&mut tx);
        assert_eq!(app.play_gen, before + 1, "one request per ending");

        assert!(app.dismiss_up_next());
        app.tick_up_next(&mut tx);
        assert!(app.up_next_countdown.is_none());
        assert!(!app.play_up_next());
    }

    #[test]
    fn deeplinks_become_commands() {
        let play = parse_deeplink("runefin://play/abc?at=12.5").unwrap();
        assert_eq!(
            (&play["cmd"], &play["item_id"]),
            (&"play".into(), &"abc".into())
        );
        assert_eq!(play["start_secs"], 12.5);
        assert_eq!(
            parse_deeplink("runefin://item/abc").unwrap()["route"],
            "detail"
        );
        assert_eq!(parse_deeplink("runefin://admin").unwrap()["route"], "admin");
        for bad in [
            "--snap",
            "runefin://play/",
            "runefin://play/a%2Fb",
            "runefin://play/a?at=-1",
            "runefin://item/a?at=1",
            "runefin://other/a",
        ] {
            assert!(parse_deeplink(bad).is_none(), "{bad}");
        }
    }
}
