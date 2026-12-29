use std::cell::Cell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use rune::tok::motion;
use rune::{Color, Image, ImageCache, NativeSurface, ScrollGlide, TextEdit, Tx, Waker};
use rune_ui::{
    ChordState, ConfirmState, Density, PaletteState, SearchBarState, SidebarState, Toast, ToastHost,
};

use runefin_core::config::{Config, ShaderPreset, ToneMapping};
use runefin_core::models::{
    AdminOverview, AudioDeviceInfo, ClipExportRequest, DownloadJob, HomePayload, ItemDetailPayload,
    MediaItem, MediaSegment, PersonPayload, PlaybackSnapshot, QueueEntry, RemoteSearchResult,
    SeerrCreateRequest, SeerrDetail, SeerrDiscoverPayload, SeerrProfileOption, SeerrRequestItem,
    SeerrRequestSummary, SeerrSearchResult, SeerrStatus, SyncPlayGroup, TrackDecision,
};
use runefin_player::{LoadRequest, PlayerCmd, PlayerEngine};

use crate::client::{DaemonBridge, DaemonReq, DaemonResp};
use crate::theme::RunefinTheme;

const HUD_IDLE: Duration = Duration::from_millis(2500);
const SKIP_PILL_IDLE: Duration = Duration::from_secs(5);
const SKIP_UNDO_TTL: Duration = Duration::from_secs(15);
const REWIND_CUE: Duration = Duration::from_millis(2400);
const SESSIONS_EVERY: Duration = Duration::from_secs(5);
/// How long an automatic advance may take before its card gives up.
const ADVANCE_TIMEOUT: Duration = Duration::from_secs(20);
const UP_NEXT_SECS: f64 = 15.0;
const HISTORY_CAP: usize = 64;
/// Most preview frames, in-flight requests or remembered failures kept for one playback.
const PREVIEW_CAP: usize = 64;
/// Preview frames are cached for one title and dropped when another load starts.
pub type PreviewKey = (String, u64);
/// Keep the shelf indices stable. Vertical order is 0, 1, 2, 5, 4, 3.
pub const HOME_QUEUE: usize = 4;
/// The "From your requests" shelf, above Tonight's Queue.
pub const HOME_FROM_REQUESTS: usize = 5;

/// Animation/Anime genres or Japanese audio mark a title for automatic Anime4K.
fn is_anime_content(item: &MediaItem) -> bool {
    let genre = item
        .genres
        .iter()
        .any(|g| g.eq_ignore_ascii_case("animation") || g.eq_ignore_ascii_case("anime"));
    let japanese_audio = item.streams.iter().any(|s| {
        s.stream_type.eq_ignore_ascii_case("Audio")
            && s.language
                .as_deref()
                .map(|l| matches!(l.trim().to_ascii_lowercase().as_str(), "ja" | "jpn"))
                .unwrap_or(false)
    });
    genre || japanese_audio
}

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
    Discover,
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
    SeerrRequest { media_type: String, tmdb_id: i64 },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DiscoverTab {
    #[default]
    Discover,
    Requests,
}

#[allow(dead_code, reason = "used by Discover views in stage 2D")]
impl DiscoverTab {
    pub fn id(self) -> &'static str {
        match self {
            Self::Discover => "discover",
            Self::Requests => "requests",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Discover => "Discover",
            Self::Requests => "Requests",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(dead_code, reason = "used by Discover views in stage 2D")]
pub enum DiscoverKind {
    #[default]
    All,
    Movies,
    Shows,
}

#[allow(dead_code, reason = "used by Discover views in stage 2D")]
impl DiscoverKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Movies => "Movies",
            Self::Shows => "Shows",
        }
    }

    fn accepts(self, media_type: &str) -> bool {
        match seerr_kind(media_type) {
            Some("movie") => matches!(self, Self::All | Self::Movies),
            Some("tv") => matches!(self, Self::All | Self::Shows),
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(dead_code, reason = "used by Discover views in stage 2D")]
pub enum RequestFilter {
    #[default]
    All,
    Active,
    Available,
    Mine,
}

#[allow(dead_code, reason = "used by Requests views in stage 2D")]
impl RequestFilter {
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Active => "Active",
            Self::Available => "Available",
            Self::Mine => "Mine",
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Active => "active",
            Self::Available => "available",
            Self::Mine => "mine",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DiscoverFocus {
    #[default]
    Grid,
    Peek,
    Requests,
}

#[derive(Clone, Debug, Default)]
pub struct DiscoverShelf<'a> {
    /// One of `0..=3`: Trending, Movies, Shows, Upcoming.
    pub index: usize,
    pub section: &'static str,
    #[allow(dead_code, reason = "used by Discover views in stage 2D")]
    pub title: &'static str,
    pub items: Vec<&'a SeerrSearchResult>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiscoverAction {
    Play,
    OpenLocal(String),
    Request { media_type: String, tmdb_id: i64 },
    RequestSeasons { media_type: String, tmdb_id: i64 },
    ViewRequests { media_type: String, tmdb_id: i64 },
    Refresh,
    Retry,
}

#[allow(dead_code, reason = "used by Discover views in stage 2D")]
impl DiscoverAction {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Play => "Play",
            Self::OpenLocal(_) => "Open in Library",
            Self::Request { media_type, .. } => {
                if seerr_kind(media_type) == Some("tv") {
                    "Request Show…"
                } else {
                    "Request Movie"
                }
            }
            Self::RequestSeasons { .. } => "Request more seasons",
            Self::ViewRequests { .. } => "View in Requests",
            Self::Refresh => "Refresh",
            Self::Retry => "Retry",
        }
    }
}

#[derive(Clone, Debug)]
pub enum DiscoverSelected<'a> {
    Local(&'a MediaItem),
    Remote(&'a SeerrSearchResult),
}

/// The draft behind `Dialog::SeerrRequest`. One App owns one sheet at a time; in-flight writes
/// are reserved in `DiscoverState::pending_requests`, so closing and reopening never double-posts.
#[derive(Default)]
pub struct SeerrRequestSheetState {
    pub server_id: Option<i32>,
    pub profile_id: Option<i32>,
    pub selected_seasons: BTreeSet<i32>,
    pub submitting: bool,
    pub error: Option<String>,
    pub attempt: u64,
    pub profiles: Vec<SeerrProfileOption>,
    pub profiles_error: Option<String>,
    pub detail: Option<SeerrDetail>,
    /// Seasons were seeded from the first successful detail load and must not be reseeded.
    pub seeded: bool,
    pub detail_gen: u64,
    pub open: bool,
}

#[allow(dead_code, reason = "used by the request sheet in stage 2D")]
impl SeerrRequestSheetState {
    pub fn profile(&self) -> Option<&SeerrProfileOption> {
        let server = self.server_id?;
        let profile = self.profile_id?;
        self.profiles
            .iter()
            .find(|p| p.server_id == server && p.profile_id == profile)
    }

    pub fn select_profile(&mut self, server_id: i32, profile_id: i32) {
        if !self.submitting
            && self
                .profiles
                .iter()
                .any(|p| p.server_id == server_id && p.profile_id == profile_id)
        {
            self.server_id = Some(server_id);
            self.profile_id = Some(profile_id);
        }
    }

    pub fn allowed_seasons(&self) -> BTreeSet<i32> {
        self.detail
            .as_ref()
            .map(seerr_allowed_seasons)
            .unwrap_or_default()
    }

    pub fn toggle_season(&mut self, season: i32) {
        if self.submitting || !self.allowed_seasons().contains(&season) {
            return;
        }
        if !self.selected_seasons.remove(&season) {
            self.selected_seasons.insert(season);
        }
    }
}

#[derive(Default)]
pub struct DiscoverState {
    pub tab: DiscoverTab,
    pub status: Option<SeerrStatus>,
    pub status_error: Option<String>,
    pub payload: Option<SeerrDiscoverPayload>,
    pub error: Option<String>,
    pub loading: bool,
    pub search: SearchBarState,
    pub search_query_sent: String,
    pub kind: DiscoverKind,
    pub missing_only: bool,
    pub search_local: Vec<MediaItem>,
    pub search_results: Vec<SeerrSearchResult>,
    pub search_error: Option<String>,
    pub search_loading: bool,
    /// 0 Trending, 1 Movies, 2 Shows, 3 Upcoming.
    pub shelf: usize,
    pub col: usize,
    shelf_cursors: [usize; 4],
    /// Local archive then Seerr results, as projected by `discover_selected_grid_item`.
    pub grid_selected: usize,
    pub peek_open: bool,
    pub peek_subject: Option<(String, i64)>,
    pub peek_detail: Option<SeerrDetail>,
    pub peek_profiles: Vec<SeerrProfileOption>,
    pub peek_profiles_error: Option<String>,
    pub peek_error: Option<String>,
    pub peek_action_btn: usize,
    pub peek_trail: Vec<(String, i64)>,
    pub requests: Vec<SeerrRequestItem>,
    pub requests_error: Option<String>,
    pub requests_loading: bool,
    pub request_filter: RequestFilter,
    pub request_selected: usize,
    /// 0 inspects the request, 1 activates a verified local target.
    pub request_action_btn: usize,
    pub cancel_confirm: HashMap<i64, ConfirmState>,
    pub focus: DiscoverFocus,
    pub discover_gen: u64,
    pub search_gen: u64,
    pub detail_gen: u64,
    pub requests_gen: u64,
    pub pending_requests: HashSet<(String, i64)>,
    pub(crate) pending_attempts: HashMap<(String, i64), u64>,
    next_attempt: u64,
    pub(crate) cancelling: HashSet<i64>,
    pub(crate) last_request_filter: RequestFilter,
}

/// An auto or manual segment skip that Backspace can take back.
#[derive(Clone, Debug)]
pub struct SkipUndo {
    pub item_id: String,
    pub segment_id: String,
    pub kind: String,
    pub from_secs: f64,
    pub at: Instant,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PlayerPopover {
    #[default]
    None,
    Tracks,
    AudioOutput,
    Speed,
    Chapters,
    Video,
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

pub const DISCOVER_SCROLL: &str = "disc-scroll";
pub const DISCOVER_REQUESTS_SCROLL: &str = "disc-requests-scroll";

/// A verified local Jellyfin ID on a Seerr result, if the daemon matched one.
pub fn local_id(sr: &SeerrSearchResult) -> Option<&str> {
    sr.jellyfin_media_id
        .as_deref()
        .filter(|id| !id.trim().is_empty())
}

/// Only a missing title with no active or available coverage can start a request. Codes win;
/// the legacy status string is a fallback for rows that carry neither code.
pub fn requestable(sr: &SeerrSearchResult) -> bool {
    if sr.id <= 0
        || !matches!(sr.media_type.as_str(), "movie" | "tv")
        || sr.is_in_library
        || local_id(sr).is_some()
        || !matches!(sr.request_status_code, None | Some(3..=5))
    {
        return false;
    }
    match sr.media_status_code {
        Some(1) => true,
        Some(4) => sr.media_type == "tv",
        Some(_) => false,
        None => match sr.status.as_deref() {
            None => true,
            Some(status) => {
                sr.media_type == "tv" && status.eq_ignore_ascii_case("partially available")
            }
        },
    }
}

fn local_tmdb_id(item: &MediaItem) -> Option<i64> {
    item.provider_ids
        .get("Tmdb")
        .or_else(|| {
            item.provider_ids
                .iter()
                .find_map(|(k, v)| k.eq_ignore_ascii_case("Tmdb").then_some(v))
        })
        .and_then(|id| id.trim().parse().ok())
        .filter(|&id| id > 0)
}

pub fn series_tmdb_id(item: &MediaItem) -> Option<i64> {
    (item.item_type == "Series")
        .then(|| local_tmdb_id(item))
        .flatten()
}

pub fn title_rank(title: &str, lower_query: &str) -> u8 {
    let title = title.trim().to_lowercase();
    if title == lower_query {
        0
    } else if title.starts_with(lower_query) {
        1
    } else if title.contains(lower_query) {
        2
    } else {
        3
    }
}

fn seerr_kind(media_type: &str) -> Option<&'static str> {
    match media_type.trim().to_ascii_lowercase().as_str() {
        "movie" => Some("movie"),
        "tv" => Some("tv"),
        _ => None,
    }
}

fn seerr_kind_of_result(sr: &SeerrSearchResult) -> Option<&'static str> {
    seerr_kind(&sr.media_type)
}

pub fn discover_shelf_section(index: usize) -> &'static str {
    match index {
        0 => "trending",
        1 => "movies",
        2 => "tv",
        _ => "upcoming",
    }
}

pub fn discover_shelf_title(index: usize) -> &'static str {
    match index {
        0 => "Trending Now",
        1 => "Popular Movies",
        2 => "Popular Series",
        _ => "Upcoming",
    }
}

/// The horizontal strip viewport key for a shelf.
pub fn discover_shelf_viewport(section: &str) -> String {
    format!("disc-shelf-scroll-{section}")
}

/// The vertical section target key for a shelf.
pub fn discover_shelf_section_key(section: &str) -> String {
    format!("disc-shelf-{section}")
}

pub fn discover_card_key(section: &str, item: &SeerrSearchResult, part: &str) -> String {
    let kind = seerr_kind_of_result(item).unwrap_or("unknown");
    format!("disc:{section}:{kind}:{}:{part}", item.id)
}

pub fn discover_local_card_key(item: &MediaItem, part: &str) -> String {
    format!("disc:local:{}:{part}", item.id)
}

pub fn discover_result_card_key(item: &SeerrSearchResult, part: &str) -> String {
    let kind = seerr_kind_of_result(item).unwrap_or("unknown");
    format!("disc:results:{kind}:{}:{part}", item.id)
}

pub fn discover_request_key(request_id: i64, part: &str) -> String {
    format!("req:{request_id}:{part}")
}

/// Regular seasons (>= 1) not yet available or covered by pending/active requests. Declined and
/// failed history does not block, and any contradictory completion or unknown code stays locked.
pub fn seerr_allowed_seasons(detail: &SeerrDetail) -> BTreeSet<i32> {
    if !matches!(detail.media_status, None | Some(1..=5))
        || detail.requests.iter().any(|r| {
            !(1..=5).contains(&r.request_status)
                || (matches!(r.request_status, 1 | 2) && r.seasons.is_empty())
        })
        || (matches!(detail.media_status, Some(2 | 3 | 5))
            && detail.seasons.iter().all(|s| s.media_status.is_none())
            && !detail
                .requests
                .iter()
                .any(|r| matches!(r.request_status, 1 | 2)))
    {
        return BTreeSet::new();
    }
    let mut seen = BTreeSet::new();
    let mut duplicates = BTreeSet::new();
    for season in &detail.seasons {
        if season.season_number >= 1 && !seen.insert(season.season_number) {
            duplicates.insert(season.season_number);
        }
    }
    let active = |status: i32, n: i32| {
        detail
            .requests
            .iter()
            .any(|r| r.request_status == status && r.seasons.contains(&n))
    };
    let completed = |n: i32| {
        detail
            .requests
            .iter()
            .any(|r| r.request_status == 5 && r.seasons.contains(&n))
    };
    let mut allowed = BTreeSet::new();
    for season in &detail.seasons {
        let n = season.season_number;
        if n < 1 || duplicates.contains(&n) {
            continue;
        }
        let covered = active(1, n) || active(2, n) || completed(n);
        let selectable = match season.media_status {
            Some(1) | None => !covered,
            Some(5) | Some(4) | Some(3) | Some(2) => false,
            _ => false,
        };
        if selectable {
            allowed.insert(n);
        }
    }
    allowed
}

pub type SeerrDetailReply = Box<(SeerrDetail, Vec<SeerrProfileOption>, Option<String>)>;

pub struct App {
    pub config: Config,
    pub theme: RunefinTheme,
    pub dark: bool,
    pub density: Density,
    pub win_w: f32,
    pub win_h: f32,
    pub win_scale: f32,
    /// Last physical pixel size sent to `runefin-player` (`PlayerCmd::Resize`).
    pub player_surface_px: [u32; 2],
    resize_due: Option<(Instant, [u32; 2])>,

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
    pub library_favorites: bool,
    pub library_sort: String,
    pub detail: Option<ItemDetailPayload>,
    pub detail_season: usize,
    pub person: Option<PersonPayload>,
    pub studio: Option<PersonPayload>,
    pub search_local: Vec<MediaItem>,
    pub search_seerr: Vec<SeerrSearchResult>,
    pub search_seerr_error: Option<String>,
    /// The last title that arrived from a Seerr request, for Home focus and navigation.
    pub last_arrived_item_id: Option<String>,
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
    pub discover: DiscoverState,
    pub seerr_sheet: SeerrRequestSheetState,

    // Artwork cache (off-UI-thread decode via Rune ImageCache)
    pub images: Option<Arc<ImageCache>>,
    pub artwork: HashMap<String, Image>,
    pub artwork_inflight: HashSet<String>,
    /// Keyed by artwork cache key, and by item id for the best artwork seen (see `ambient_tint`).
    pub ambient_tints: HashMap<String, Color>,
    /// Timeline preview frames keyed by item id and quantized timestamp.
    pub preview_thumbs: HashMap<PreviewKey, Image>,
    pub preview_inflight: HashSet<PreviewKey>,
    pub preview_failed: HashSet<PreviewKey>,

    // Embedded Zero-Copy Player
    pub surface: NativeSurface,
    pub player: Option<PlayerEngine>,
    pub active_item: Option<MediaItem>,
    pub active_decision: Option<TrackDecision>,
    pub active_segments: Vec<MediaSegment>,
    pub playback: PlaybackSnapshot,
    /// Effective chapter-marker visibility for the current playback.
    pub show_chapter_markers: bool,
    /// Set by a live toggle in the player; cleared by a new playback.
    chapter_markers_live: bool,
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
    /// The last auto or manual skip, while Backspace can still take it back.
    pub last_skip_undo: Option<SkipUndo>,
    /// Segments the viewer undid, which automatic skip must leave alone for this load.
    pub suppressed_segments: HashSet<String>,
    #[cfg(test)]
    pub(crate) seek_cmds: Vec<f64>,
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
    pub desktop: Option<crate::desktop_media::DesktopMedia>,
    pub waker: Option<Waker>,
}

impl App {
    pub fn new() -> Self {
        let config = Config::load_or_default();
        let dark = config.dark_mode;
        let show_chapter_markers = config.playback.show_chapter_markers;
        Self {
            config,
            theme: RunefinTheme::ScreeningRoom,
            dark,
            density: Density::Standard,
            win_w: 1360.0,
            win_h: 860.0,
            win_scale: 1.0,
            player_surface_px: [1920, 1080],
            resize_due: None,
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
            library_favorites: false,
            library_sort: "title".into(),
            detail: None,
            detail_season: 0,
            person: None,
            studio: None,
            search_local: Vec::new(),
            search_seerr: Vec::new(),
            search_seerr_error: None,
            last_arrived_item_id: None,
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
            discover: DiscoverState::default(),
            seerr_sheet: SeerrRequestSheetState::default(),
            images: None,
            artwork: HashMap::new(),
            artwork_inflight: HashSet::new(),
            ambient_tints: HashMap::new(),
            preview_thumbs: HashMap::new(),
            preview_inflight: HashSet::new(),
            preview_failed: HashSet::new(),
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
            show_chapter_markers,
            chapter_markers_live: false,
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
            last_skip_undo: None,
            suppressed_segments: HashSet::new(),
            #[cfg(test)]
            seek_cmds: Vec::new(),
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
            desktop: None,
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
        self.desktop = crate::desktop_media::DesktopMedia::start(waker.clone());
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
                            favorites: self.library_favorites,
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
        if self.route == Route::Discover && next != Route::Discover {
            self.discover.discover_gen = self.discover.discover_gen.wrapping_add(1);
            self.discover.search_gen = self.discover.search_gen.wrapping_add(1);
            self.discover.detail_gen = self.discover.detail_gen.wrapping_add(1);
            self.discover.requests_gen = self.discover.requests_gen.wrapping_add(1);
            self.seerr_sheet.detail_gen = self.seerr_sheet.detail_gen.wrapping_add(1);
            self.disarm_discover_confirms();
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
                    favorites: self.library_favorites,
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
            Route::Discover => {
                self.discover.error = None;
                self.load_seerr_discover(false);
                self.load_seerr_requests();
                self.send(DaemonReq::FetchSeerrStatus);
                if restore {
                    self.refresh_discover_search();
                    self.refresh_active_peek();
                }
            }
            Route::Settings => self.send(DaemonReq::FetchSeerrStatus),
            Route::Player => {}
        }
        if restore {
            self.reveal_selection(Duration::ZERO);
        }
    }

    // ---- Discover & Seerr ----

    pub fn load_seerr_discover(&mut self, refresh: bool) {
        self.discover.discover_gen = self.discover.discover_gen.wrapping_add(1);
        let r#gen = self.discover.discover_gen;
        self.discover.loading = true;
        self.discover.error = None;
        self.send(DaemonReq::FetchSeerrDiscover { refresh, r#gen });
    }

    pub fn load_seerr_requests(&mut self) {
        self.discover.requests_gen = self.discover.requests_gen.wrapping_add(1);
        let r#gen = self.discover.requests_gen;
        self.discover.requests_loading = true;
        self.send(DaemonReq::FetchSeerrRequests {
            filter: "all".into(),
            take: 200,
            r#gen,
        });
    }

    pub(crate) fn refresh_discover_search(&mut self) {
        let query = self.discover.search.query().trim().to_owned();
        if !query.is_empty() && self.route == Route::Discover {
            self.discover.search_gen = self.discover.search_gen.wrapping_add(1);
            self.discover.search_loading = true;
            self.discover.search_query_sent.clone_from(&query);
            self.send(DaemonReq::FetchSeerrSearch {
                query,
                page: 1,
                r#gen: self.discover.search_gen,
            });
        }
    }

    fn dispatch_discover_search(&mut self, query: &str) {
        let query = query.trim().to_string();
        self.discover.search_gen = self.discover.search_gen.wrapping_add(1);
        let r#gen = self.discover.search_gen;
        self.discover.search_query_sent = query.clone();
        self.discover.search_local.clear();
        self.discover.search_results.clear();
        self.discover.search_error = None;
        self.discover.grid_selected = 0;
        self.discover.search_loading = !query.is_empty();
        if !query.is_empty() {
            self.send(DaemonReq::FetchSeerrSearch {
                query,
                page: 1,
                r#gen,
            });
        }
    }

    /// Prefills the Discover editor with a literal query and starts one new search generation.
    #[allow(
        dead_code,
        reason = "used by Library and collection bridges in stage 2D"
    )]
    pub fn open_discover_search(&mut self, query: &str) {
        if self.route != Route::Discover {
            self.navigate(Route::Discover);
        }
        self.discover.tab = DiscoverTab::Discover;
        self.discover.peek_open = false;
        self.discover.peek_trail.clear();
        self.discover.search.open = true;
        self.discover.search.edit = TextEdit::new(query);
        self.discover.kind = DiscoverKind::All;
        self.discover.missing_only = false;
        self.discover.focus = DiscoverFocus::Grid;
        self.discover.cancel_confirm.clear();
        self.dispatch_discover_search(query);
    }

    pub fn clear_discover_search(&mut self) {
        self.discover.search.open = false;
        self.discover.search.edit = TextEdit::new("");
        self.discover.search_query_sent.clear();
        self.discover.search_gen = self.discover.search_gen.wrapping_add(1);
        self.discover.search_local.clear();
        self.discover.search_results.clear();
        self.discover.search_error = None;
        self.discover.search_loading = false;
        self.discover.kind = DiscoverKind::All;
        self.discover.missing_only = false;
        self.discover.grid_selected = 0;
        self.disarm_discover_confirms();
    }

    pub fn commit_discover_search(&mut self) {
        let query = self.discover.search.query().trim().to_string();
        if query.is_empty() {
            if !self.discover.search_query_sent.is_empty()
                || !self.discover.search_local.is_empty()
                || !self.discover.search_results.is_empty()
            {
                self.dispatch_discover_search("");
            }
        } else if query != self.discover.search_query_sent
            || (self.discover.search_error.is_some() && self.discover.search_results.is_empty())
        {
            self.dispatch_discover_search(&query);
        }
        self.discover.search.open = false;
        self.discover.focus = DiscoverFocus::Grid;
    }

    pub fn set_discover_tab(&mut self, tab: DiscoverTab) {
        if self.discover.tab == tab {
            return;
        }
        self.discover.tab = tab;
        self.discover.peek_open = false;
        self.discover.peek_trail.clear();
        self.discover.peek_action_btn = 0;
        self.disarm_discover_confirms();
        match tab {
            DiscoverTab::Requests => {
                self.discover.focus = DiscoverFocus::Requests;
                if self.route == Route::Discover && !self.discover.requests_loading {
                    self.load_seerr_requests();
                }
            }
            DiscoverTab::Discover => {
                self.discover.focus = DiscoverFocus::Grid;
            }
        }
    }

    pub fn set_request_filter(&mut self, filter: RequestFilter) {
        self.discover.request_filter = filter;
        self.discover.last_request_filter = filter;
        self.discover.request_selected = 0;
        self.discover.focus = DiscoverFocus::Requests;
        self.disarm_discover_confirms();
    }

    pub fn disarm_discover_confirms(&mut self) {
        self.discover.request_action_btn = 0;
        for state in self.discover.cancel_confirm.values_mut() {
            state.disarm();
        }
        self.discover.cancel_confirm.clear();
    }

    pub fn discover_search_active(&self) -> bool {
        !self.discover.search.query().trim().is_empty()
    }

    fn discover_missing_ok(&self, sr: &SeerrSearchResult) -> bool {
        if !self.discover.missing_only {
            return true;
        }
        if sr.is_in_library
            || sr
                .jellyfin_media_id
                .as_deref()
                .is_some_and(|id| !id.trim().is_empty())
        {
            return false;
        }
        sr.media_status_code != Some(5)
    }

    fn discover_result_visible(&self, sr: &SeerrSearchResult) -> bool {
        seerr_kind_of_result(sr).is_some()
            && sr.id > 0
            && self.discover.kind.accepts(&sr.media_type)
            && self.discover_missing_ok(sr)
    }

    fn discover_shelf_items(&self, index: usize) -> Vec<&SeerrSearchResult> {
        let Some(payload) = &self.discover.payload else {
            return Vec::new();
        };
        let raw: Vec<&SeerrSearchResult> = match index {
            0 => payload.trending.iter().collect(),
            1 => payload.movies.iter().collect(),
            2 => payload.tv.iter().collect(),
            _ => {
                let mut out = Vec::new();
                let mut i = 0;
                loop {
                    let mut any = false;
                    if let Some(item) = payload.upcoming_movies.get(i) {
                        out.push(item);
                        any = true;
                    }
                    if let Some(item) = payload.upcoming_tv.get(i) {
                        out.push(item);
                        any = true;
                    }
                    if !any {
                        break;
                    }
                    i += 1;
                }
                out
            }
        };
        let mut seen = HashSet::new();
        let mut items = Vec::new();
        for sr in raw {
            let Some(kind) = seerr_kind_of_result(sr) else {
                continue;
            };
            if sr.id <= 0 {
                continue;
            }
            if !seen.insert((kind, sr.id)) {
                continue;
            }
            if self.discover.kind.accepts(&sr.media_type) && self.discover_missing_ok(sr) {
                items.push(sr);
            }
        }
        items
    }

    /// Shelves that survive the current kind/missing filters, in display order. Empty while a
    /// search query is active because results replace the shelves.
    pub fn discover_visible_shelves(&self) -> Vec<DiscoverShelf<'_>> {
        if self.discover_search_active() {
            return Vec::new();
        }
        let mut trending = HashSet::new();
        (0..=3)
            .filter_map(|index| {
                let mut items = self.discover_shelf_items(index);
                let key = |sr: &SeerrSearchResult| (seerr_kind_of_result(sr), sr.id);
                if index == 0 {
                    trending.extend(items.iter().take(7).map(|sr| key(sr)));
                } else if matches!(index, 1 | 2) {
                    let fresh = |sr: &&SeerrSearchResult| !trending.contains(&key(sr));
                    if items.iter().filter(|sr| fresh(sr)).count() >= 7 {
                        items.retain(fresh);
                    }
                }
                (!items.is_empty()).then(|| DiscoverShelf {
                    index,
                    section: discover_shelf_section(index),
                    title: discover_shelf_title(index),
                    items,
                })
            })
            .collect()
    }

    pub fn discover_filtered_results(&self) -> Vec<&SeerrSearchResult> {
        let local = self.discover_filtered_local();
        self.discover
            .search_results
            .iter()
            .filter(|sr| {
                self.discover_result_visible(sr)
                    && !local_id(sr).is_some_and(|id| local.iter().any(|item| item.id == id))
            })
            .collect()
    }

    pub fn discover_filtered_local(&self) -> Vec<&MediaItem> {
        if self.discover.missing_only {
            return Vec::new();
        }
        self.discover
            .search_local
            .iter()
            .filter(|item| {
                if item.id.trim().is_empty() {
                    return false;
                }
                let kind = item.item_type.to_ascii_lowercase();
                match kind.as_str() {
                    "movie" | "film" => {
                        matches!(self.discover.kind, DiscoverKind::All | DiscoverKind::Movies)
                    }
                    "series" | "tv" | "show" => {
                        matches!(self.discover.kind, DiscoverKind::All | DiscoverKind::Shows)
                    }
                    _ => false,
                }
            })
            .collect()
    }

    fn request_active(row: &SeerrRequestItem) -> bool {
        matches!(row.request_status, 1 | 2) && row.media_status != Some(5)
    }

    fn request_matches_filter(&self, row: &SeerrRequestItem, filter: RequestFilter) -> bool {
        match filter {
            RequestFilter::All => true,
            RequestFilter::Active => Self::request_active(row),
            RequestFilter::Available => row.media_status == Some(5),
            RequestFilter::Mine => {
                let Some(uid) = self.discover.status.as_ref().and_then(|s| s.seerr_user_id) else {
                    return false;
                };
                row.requested_by_id == Some(uid)
            }
        }
    }

    /// Loaded requests in server order, narrowed to the active filter. Counts are only ever over
    /// these loaded rows; nothing infers a global total.
    pub fn discover_filtered_requests(&self) -> Vec<SeerrRequestItem> {
        let filter = self.discover.request_filter;
        self.discover
            .requests
            .iter()
            .filter(|row| self.request_matches_filter(row, filter))
            .cloned()
            .collect()
    }

    pub fn discover_active_count(&self) -> usize {
        self.discover
            .requests
            .iter()
            .filter(|row| Self::request_active(row))
            .count()
    }

    fn discover_request_count(&self, filter: RequestFilter) -> usize {
        self.discover
            .requests
            .iter()
            .filter(|row| self.request_matches_filter(row, filter))
            .count()
    }

    pub fn discover_selected_result_request(&self) -> Option<SeerrRequestItem> {
        self.discover
            .requests
            .iter()
            .filter(|row| self.request_matches_filter(row, self.discover.request_filter))
            .nth(self.discover.request_selected)
            .cloned()
    }

    pub fn discover_selected_grid_item(&self) -> Option<DiscoverSelected<'_>> {
        let local = self.discover_filtered_local();
        let remote = self.discover_filtered_results();
        let total = local.len() + remote.len();
        if total == 0 {
            return None;
        }
        let at = self.discover.grid_selected.min(total - 1);
        if at < local.len() {
            Some(DiscoverSelected::Local(local[at]))
        } else {
            Some(DiscoverSelected::Remote(remote[at - local.len()]))
        }
    }

    fn discover_selected_shelf(&self) -> Option<DiscoverShelf<'_>> {
        let shelves = self.discover_visible_shelves();
        shelves
            .iter()
            .find(|s| s.index == self.discover.shelf)
            .or_else(|| {
                shelves
                    .iter()
                    .min_by_key(|s| s.index.abs_diff(self.discover.shelf))
            })
            .cloned()
    }

    pub fn discover_selected_shelf_item(&self) -> Option<&SeerrSearchResult> {
        let shelf = self.discover_selected_shelf()?;
        shelf
            .items
            .get(self.discover.col.min(shelf.items.len().saturating_sub(1)))
            .copied()
    }

    pub fn discover_can_peek(&self) -> bool {
        self.discover_selected_subject().is_some()
    }

    fn discover_selected_subject(&self) -> Option<(String, i64)> {
        if self.discover.tab == DiscoverTab::Requests {
            let row = self.discover_selected_result_request()?;
            let kind = seerr_kind(&row.media_type)?;
            return (row.tmdb_id > 0).then(|| (kind.to_string(), row.tmdb_id));
        }
        if self.discover_search_active() {
            let sr = match self.discover_selected_grid_item()? {
                DiscoverSelected::Remote(sr) => sr,
                DiscoverSelected::Local(item) => {
                    if let Some(id) = local_tmdb_id(item) {
                        let kind = match item.item_type.to_ascii_lowercase().as_str() {
                            "movie" | "film" => "movie",
                            "series" | "tv" | "show" => "tv",
                            _ => return None,
                        };
                        return Some((kind.into(), id));
                    }
                    self.discover
                        .search_results
                        .iter()
                        .find(|sr| local_id(sr) == Some(item.id.as_str()))?
                }
            };
            let kind = seerr_kind_of_result(sr)?;
            return (sr.id > 0).then(|| (kind.to_string(), sr.id));
        }
        let sr = self.discover_selected_shelf_item()?;
        let kind = seerr_kind_of_result(sr)?;
        (sr.id > 0).then(|| (kind.to_string(), sr.id))
    }

    fn reconcile_discover_selection(&mut self) {
        if !self.discover_search_active() {
            let (index, len) = self
                .discover_selected_shelf()
                .map_or((0, 0), |s| (s.index, s.items.len()));
            self.discover.shelf = index;
            self.discover.col = self.discover.col.min(len.saturating_sub(1));
        }
        let total = self.discover_filtered_local().len() + self.discover_filtered_results().len();
        self.discover.grid_selected = if total == 0 {
            0
        } else {
            self.discover.grid_selected.min(total - 1)
        };
        let requests = self.discover_request_count(self.discover.request_filter);
        self.discover.request_selected = if requests == 0 {
            0
        } else {
            self.discover.request_selected.min(requests - 1)
        };
    }

    /// Whether Peek has room to dock beside the grid, per the breakpoint ledger.
    pub fn discover_peek_docked(&self) -> bool {
        if !self.discover.peek_open || self.discover.peek_subject.is_none() {
            return false;
        }
        let rail = if self.sidebar.open && self.win_w >= crate::COMPACT_W {
            self.sidebar.width
        } else {
            0.0
        };
        let sheet = self.win_w - rail - 16.0;
        self.win_w >= 1040.0 && sheet >= 756.0
    }

    pub fn discover_grid_cols(&self) -> usize {
        let rail = if self.sidebar.open && self.win_w >= crate::COMPACT_W {
            self.sidebar.width
        } else {
            0.0
        };
        let sheet = self.win_w - rail - 16.0;
        let reserved = if self.discover_peek_docked() {
            356.0
        } else {
            0.0
        };
        let inner = (sheet - reserved - 48.0).max(260.0);
        ((inner / 176.0).floor() as usize).clamp(2, 7)
    }

    /// Actions for the open Peek subject, resolved from one ordered list. Rendering, focus and
    /// dispatch all share this evidence so a stale action never fires.
    pub fn discover_peek_actions(&self) -> Vec<DiscoverAction> {
        let Some((media_type, tmdb_id)) = self.discover.peek_subject.clone() else {
            return Vec::new();
        };
        let Some(kind) = seerr_kind(&media_type) else {
            return Vec::new();
        };
        if let Some(detail) = &self.discover.peek_detail {
            if detail.id != tmdb_id || seerr_kind(&detail.media_type) != Some(kind) {
                // A late reply for another title never supplies this Peek's actions.
                return Vec::new();
            }
            return discover_actions_for_detail(detail, kind, tmdb_id);
        }
        if self.discover.peek_error.is_some() {
            vec![DiscoverAction::Retry]
        } else {
            Vec::new()
        }
    }

    fn sync_discover_peek(&mut self) {
        if !self.discover.peek_open {
            return;
        }
        let Some(subject) = self.discover_selected_subject() else {
            self.close_discover_peek();
            self.discover.peek_subject = None;
            self.discover.peek_detail = None;
            return;
        };
        if self.discover.peek_subject.as_ref() == Some(&subject) {
            return;
        }
        self.discover.peek_subject = Some(subject);
        self.discover.peek_trail.clear();
        self.fetch_discover_peek_detail();
    }

    fn open_discover_peek_root(&mut self, media_type: &str, tmdb_id: i64) {
        let Some(kind) = seerr_kind(media_type) else {
            return;
        };
        if tmdb_id <= 0 {
            return;
        }
        let subject = (kind.to_string(), tmdb_id);
        if self.discover.peek_subject.as_ref() == Some(&subject) {
            self.discover.peek_action_btn = self
                .discover
                .peek_action_btn
                .min(self.discover_peek_actions().len().saturating_sub(1));
        } else {
            self.discover.peek_subject = Some(subject);
            self.discover.peek_trail.clear();
            self.fetch_discover_peek_detail();
        }
        self.discover.peek_open = true;
        self.discover.focus = DiscoverFocus::Peek;
    }

    /// Follows a related title inside Peek, keeping the previous subject on the trail.
    #[allow(dead_code, reason = "used by Peek similar cards in stage 2D")]
    pub fn show_discover_peek_subject(&mut self, media_type: &str, tmdb_id: i64) {
        let Some(kind) = seerr_kind(media_type) else {
            return;
        };
        if tmdb_id <= 0 {
            return;
        }
        let subject = (kind.to_string(), tmdb_id);
        if self.discover.peek_subject.as_ref() == Some(&subject) {
            return;
        }
        if let Some(prev) = self.discover.peek_subject.take() {
            self.discover.peek_trail.push(prev);
        }
        self.discover.peek_subject = Some(subject);
        self.discover.peek_open = true;
        self.discover.focus = DiscoverFocus::Peek;
        self.fetch_discover_peek_detail();
    }

    fn fetch_discover_peek_detail(&mut self) {
        let Some((media_type, tmdb_id)) = self.discover.peek_subject.clone() else {
            return;
        };
        let Some(kind) = seerr_kind(&media_type) else {
            return;
        };
        // Peek and the sheet share a wire response. Never issue the same generation to both.
        self.discover.detail_gen = self
            .discover
            .detail_gen
            .max(self.seerr_sheet.detail_gen)
            .wrapping_add(1);
        let r#gen = self.discover.detail_gen;
        self.discover.peek_detail = None;
        self.discover.peek_profiles.clear();
        self.discover.peek_profiles_error = None;
        self.discover.peek_error = None;
        self.discover.peek_action_btn = 0;
        self.send(DaemonReq::FetchSeerrDetail {
            media_type: kind.to_string(),
            tmdb_id,
            r#gen,
        });
    }

    fn close_discover_peek(&mut self) {
        self.discover.peek_open = false;
        self.discover.peek_trail.clear();
        self.discover.focus = if self.discover.tab == DiscoverTab::Requests {
            DiscoverFocus::Requests
        } else {
            DiscoverFocus::Grid
        };
    }

    pub fn toggle_discover_peek(&mut self) {
        if !self.discover.peek_open
            && let Some((kind, id)) = self.discover_selected_subject()
        {
            self.discover.peek_action_btn = 0;
            self.open_discover_peek_root(&kind, id);
        } else {
            self.close_discover_peek();
        }
    }

    fn queue_reveal(
        &mut self,
        viewport: String,
        target: String,
        horizontal: bool,
        lead: f32,
        trail: f32,
        align_start: bool,
    ) {
        self.push_reveal(ScrollReveal {
            viewport,
            target,
            horizontal,
            lead,
            trail,
            align_start,
            not_before: Instant::now(),
            tries: 3,
        });
    }

    fn queue_discover_shelf_vertical(&mut self) -> Option<&'static str> {
        let section = self.discover_selected_shelf()?.section;
        self.queue_reveal(
            DISCOVER_SCROLL.into(),
            discover_shelf_section_key(section),
            false,
            30.0,
            0.0,
            true,
        );
        Some(section)
    }

    fn queue_discover_vertical(&mut self) {
        if self.discover.tab == DiscoverTab::Requests {
            if let Some(row) = self.discover_selected_result_request() {
                self.queue_reveal(
                    DISCOVER_REQUESTS_SCROLL.into(),
                    discover_request_key(row.id, "row"),
                    false,
                    22.0,
                    22.0,
                    false,
                );
            }
            return;
        }
        if self.discover.focus == DiscoverFocus::Peek {
            return;
        }
        if self.discover_search_active() {
            match self.discover_selected_grid_item() {
                Some(DiscoverSelected::Local(item)) => self.queue_reveal(
                    DISCOVER_SCROLL.into(),
                    discover_local_card_key(item, "card"),
                    false,
                    22.0,
                    22.0,
                    false,
                ),
                Some(DiscoverSelected::Remote(item)) => self.queue_reveal(
                    DISCOVER_SCROLL.into(),
                    discover_result_card_key(item, "card"),
                    false,
                    22.0,
                    22.0,
                    false,
                ),
                None => {}
            }
        } else if self.queue_discover_shelf_vertical().is_some()
            && self.discover.col > 0
            && let Some(shelf) = self.discover_selected_shelf()
            && let Some(item) = shelf
                .items
                .get(self.discover.col.min(shelf.items.len().saturating_sub(1)))
        {
            self.queue_reveal(
                discover_shelf_viewport(shelf.section),
                discover_card_key(shelf.section, item, "card"),
                true,
                28.0,
                28.0,
                false,
            );
        }
    }

    fn reveal_discover_selection(&mut self, _delay: Duration) {
        self.queue_discover_vertical();
        if self.discover.tab == DiscoverTab::Discover
            && !self.discover_search_active()
            && self.discover.focus != DiscoverFocus::Peek
            && self.discover.col == 0
            && let Some(shelf) = self.discover_selected_shelf()
        {
            self.scroll_target_pending = Some((discover_shelf_viewport(shelf.section), 0.0, 0.0));
        }
    }

    fn queue_shelf_card_reveal(&mut self, tx: &mut Tx) {
        let Some(shelf) = self.discover_selected_shelf() else {
            return;
        };
        let viewport = discover_shelf_viewport(shelf.section);
        let at = self.discover.col.min(shelf.items.len().saturating_sub(1));
        if at == 0 {
            self.scroll_reveals
                .retain(|r| r.viewport != viewport || !r.horizontal);
            tx.scroll_to_with(viewport, 0.0, 0.0, motion::SNAPPY);
            return;
        }
        if let Some(item) = shelf.items.get(at) {
            self.queue_reveal(
                viewport,
                discover_card_key(shelf.section, item, "card"),
                true,
                28.0,
                28.0,
                false,
            );
        }
    }

    pub fn move_discover(&mut self, dx: isize, dy: isize, tx: &mut Tx) -> bool {
        if self.route != Route::Discover || (dx == 0 && dy == 0) {
            return false;
        }
        if self.discover.focus == DiscoverFocus::Peek {
            return self.move_discover_peek(dx, dy);
        }
        if self.discover.tab == DiscoverTab::Requests {
            return self.move_discover_requests(dx, dy);
        }
        if self.discover.focus == DiscoverFocus::Requests {
            self.discover.focus = DiscoverFocus::Grid;
        }
        if self.discover_search_active() {
            self.move_discover_grid(dx, dy)
        } else {
            self.move_discover_shelves(dx, dy, tx)
        }
    }

    fn move_discover_peek(&mut self, dx: isize, dy: isize) -> bool {
        let count = self.discover_peek_actions().len();
        if dx < 0 && self.discover.peek_action_btn == 0 {
            let docked = self.discover_peek_docked();
            self.discover.focus = if self.discover.tab == DiscoverTab::Requests {
                DiscoverFocus::Requests
            } else {
                DiscoverFocus::Grid
            };
            if !docked {
                self.discover.peek_open = false;
            }
            return true;
        }
        if count > 0 {
            let next = (self.discover.peek_action_btn as isize + dx + dy)
                .clamp(0, (count - 1) as isize) as usize;
            self.discover.peek_action_btn = next;
            return true;
        }
        false
    }

    fn move_discover_requests(&mut self, dx: isize, dy: isize) -> bool {
        let list = self.discover_filtered_requests();
        if list.is_empty() {
            return false;
        }
        let cur = self.discover.request_selected.min(list.len() - 1);
        if dx != 0 {
            self.disarm_discover_confirms();
            if dx > 0
                && list[cur]
                    .jellyfin_media_id
                    .as_deref()
                    .is_some_and(|id| !id.trim().is_empty())
            {
                self.discover.request_action_btn = 1;
            }
            return true;
        }
        let next = (cur as isize + dy).clamp(0, (list.len() - 1) as isize) as usize;
        if next == cur {
            return true;
        }
        self.discover.request_selected = next;
        self.disarm_discover_confirms();
        self.queue_discover_vertical();
        true
    }

    fn move_discover_grid(&mut self, dx: isize, dy: isize) -> bool {
        let local_len = self.discover_filtered_local().len();
        let remote_len = self.discover_filtered_results().len();
        let total = local_len + remote_len;
        if total == 0 {
            return false;
        }
        let cols = self.discover_grid_cols().max(1);
        let local_rows = local_len.div_ceil(cols);
        let remote_rows = remote_len.div_ceil(cols);
        let total_rows = local_rows + remote_rows;
        let at = self.discover.grid_selected.min(total - 1);
        let (row, col) = if at < local_len {
            (at / cols, at % cols)
        } else {
            let j = at - local_len;
            (local_rows + j / cols, j % cols)
        };
        let row_index = |r: usize, c: usize| -> Option<usize> {
            if r < local_rows {
                let start = r * cols;
                let end = ((r + 1) * cols).min(local_len);
                (start < end).then(|| start + c.min(end - start - 1))
            } else {
                let rr = r - local_rows;
                let start = rr * cols;
                let end = ((rr + 1) * cols).min(remote_len);
                (start < end).then(|| local_len + start + c.min(end - start - 1))
            }
        };
        let next = if dx != 0 {
            let Some(lo) = row_index(row, 0) else {
                return false;
            };
            let hi = if row < local_rows {
                ((row + 1) * cols).min(local_len) - 1
            } else {
                let rr = row - local_rows;
                local_len + ((rr + 1) * cols).min(remote_len) - 1
            };
            let candidate = (at as isize + dx).clamp(lo as isize, hi as isize) as usize;
            if dx > 0 && at == hi && self.discover_peek_docked() {
                self.discover.focus = DiscoverFocus::Peek;
                self.discover.peek_action_btn = 0;
                return true;
            }
            candidate
        } else {
            let target_row = (row as isize + dy).clamp(0, (total_rows - 1) as isize) as usize;
            row_index(target_row, col).unwrap_or(at)
        };
        if next == at {
            return true;
        }
        self.discover.grid_selected = next;
        self.queue_discover_vertical();
        self.sync_discover_peek();
        true
    }

    fn move_discover_shelves(&mut self, dx: isize, dy: isize, tx: &mut Tx) -> bool {
        let shelves = self.discover_visible_shelves();
        if shelves.is_empty() {
            return false;
        }
        let pos = shelves
            .iter()
            .enumerate()
            .min_by_key(|(_, shelf)| shelf.index.abs_diff(self.discover.shelf))
            .map_or(0, |(i, _)| i);
        let next = (pos as isize + dy).clamp(0, shelves.len() as isize - 1) as usize;
        let index = shelves[next].index;
        let last = shelves[next].items.len() - 1;
        self.discover.shelf_cursors[shelves[pos].index] = self.discover.col;
        self.discover.shelf = index;
        self.discover.col = self.discover.shelf_cursors[index]
            .saturating_add_signed(dx)
            .min(last);
        if dy != 0 {
            self.queue_discover_shelf_vertical();
        }
        self.queue_shelf_card_reveal(tx);
        self.sync_discover_peek();
        true
    }

    pub fn activate_discover(&mut self, play: bool, tx: &mut Tx) -> bool {
        if self.route != Route::Discover {
            return false;
        }
        if self.discover.focus == DiscoverFocus::Peek {
            return self.activate_discover_peek(play, tx);
        }
        if self.discover.tab == DiscoverTab::Requests {
            let Some(row) = self.discover_selected_result_request() else {
                return false;
            };
            if play || (self.discover.request_action_btn == 1 && row.jellyfin_media_id.is_some()) {
                return self.activate_request_target(&row, tx);
            }
            // Enter inspects the typed subject in Peek.
            self.open_discover_peek_root(&row.media_type, row.tmdb_id);
            return true;
        }
        if self.discover_search_active() {
            match self.discover_selected_grid_item() {
                Some(DiscoverSelected::Local(item)) => {
                    if play && item.item_type.eq_ignore_ascii_case("movie") {
                        self.play_item(item.id.clone(), None);
                    } else {
                        self.navigate(Route::Detail(item.id.clone()));
                    }
                    true
                }
                Some(DiscoverSelected::Remote(sr)) => {
                    self.activate_seerr_result(&sr.clone(), play, tx)
                }
                None => false,
            }
        } else {
            let Some(sr) = self.discover_selected_shelf_item() else {
                return false;
            };
            self.activate_seerr_result(&sr.clone(), play, tx)
        }
    }

    fn activate_discover_peek(&mut self, play: bool, tx: &mut Tx) -> bool {
        let actions = self.discover_peek_actions();
        let action = if play {
            actions
                .iter()
                .find(|a| matches!(a, DiscoverAction::Play | DiscoverAction::OpenLocal(_)))
                .or_else(|| actions.get(self.discover.peek_action_btn))
        } else {
            actions.get(self.discover.peek_action_btn)
        };
        let Some(action) = action.cloned() else {
            return false;
        };
        match action {
            DiscoverAction::Play => {
                let Some(local) = self
                    .discover
                    .peek_detail
                    .as_ref()
                    .and_then(|d| d.jellyfin_media_id.clone())
                else {
                    return false;
                };
                self.play_item(local, None);
                true
            }
            DiscoverAction::OpenLocal(id) => {
                self.navigate(Route::Detail(id));
                true
            }
            DiscoverAction::Request {
                media_type,
                tmdb_id,
            }
            | DiscoverAction::RequestSeasons {
                media_type,
                tmdb_id,
            } => {
                self.open_seerr_request_sheet(&media_type, tmdb_id);
                true
            }
            DiscoverAction::ViewRequests {
                media_type,
                tmdb_id,
            } => self.view_seerr_in_requests(&media_type, tmdb_id, tx),
            DiscoverAction::Refresh | DiscoverAction::Retry => {
                self.fetch_discover_peek_detail();
                true
            }
        }
    }

    fn activate_seerr_result(&mut self, sr: &SeerrSearchResult, play: bool, tx: &mut Tx) -> bool {
        let Some(kind) = seerr_kind_of_result(sr) else {
            return false;
        };
        if sr.id <= 0 {
            return false;
        }
        if let Some(local) = sr
            .jellyfin_media_id
            .as_deref()
            .filter(|id| !id.trim().is_empty())
        {
            if play && kind == "movie" {
                self.play_item(local.to_string(), None);
            } else {
                self.navigate(Route::Detail(local.to_string()));
            }
            return true;
        }
        let active = matches!(sr.media_status_code, Some(2 | 3))
            || matches!(sr.request_status_code, Some(1 | 2));
        if active {
            return self.view_seerr_in_requests(kind, sr.id, tx);
        }
        if requestable(sr) {
            self.open_seerr_request_sheet(kind, sr.id);
            return true;
        }
        self.open_discover_peek_root(kind, sr.id);
        true
    }

    fn activate_request_target(&mut self, row: &SeerrRequestItem, _tx: &mut Tx) -> bool {
        let Some(kind) = seerr_kind(&row.media_type) else {
            return false;
        };
        if let Some(local) = row
            .jellyfin_media_id
            .as_deref()
            .filter(|id| !id.trim().is_empty())
        {
            if kind == "movie" {
                self.play_item(local.to_string(), None);
            } else {
                self.navigate(Route::Detail(local.to_string()));
            }
            return true;
        }
        if row.media_status == Some(5)
            || row.request_status == 5
            || (matches!(row.request_status, 1 | 2) && row.media_status != Some(5))
        {
            self.open_discover_peek_root(kind, row.tmdb_id);
            return true;
        }
        if matches!(row.media_status, None | Some(1) | Some(4)) {
            self.open_seerr_request_sheet(kind, row.tmdb_id);
            return true;
        }
        self.open_discover_peek_root(kind, row.tmdb_id);
        true
    }

    fn view_seerr_in_requests(&mut self, media_type: &str, tmdb_id: i64, tx: &mut Tx) -> bool {
        let Some(kind) = seerr_kind(media_type) else {
            return false;
        };
        self.discover.tab = DiscoverTab::Requests;
        self.discover.focus = DiscoverFocus::Requests;
        self.disarm_discover_confirms();
        let matches =
            |r: &SeerrRequestItem| r.tmdb_id == tmdb_id && seerr_kind(&r.media_type) == Some(kind);
        let filtered = self.discover_filtered_requests();
        if let Some(pos) = filtered.iter().position(matches) {
            self.discover.request_selected = pos;
            self.queue_discover_vertical();
            return true;
        }
        if let Some(row) = self.discover.requests.iter().find(|r| matches(r)).cloned() {
            if self.discover.request_filter != RequestFilter::All {
                self.discover.request_filter = RequestFilter::All;
                self.discover.last_request_filter = RequestFilter::All;
            }
            let filtered = self.discover_filtered_requests();
            self.discover.request_selected =
                filtered.iter().position(|r| r.id == row.id).unwrap_or(0);
            self.queue_discover_vertical();
            return true;
        }
        self.load_seerr_requests();
        self.toast(
            "title is not in the loaded requests yet",
            Some("Refreshing requests…".into()),
            tx,
        );
        true
    }

    pub fn discover_back(&mut self, _tx: &mut Tx) -> bool {
        if self.route != Route::Discover {
            return false;
        }
        if self.discover.peek_open {
            if let Some(prev) = self.discover.peek_trail.pop() {
                self.discover.peek_subject = Some(prev);
                self.discover.focus = DiscoverFocus::Peek;
                self.fetch_discover_peek_detail();
            } else {
                self.close_discover_peek();
            }
            return true;
        }
        if self.discover.tab == DiscoverTab::Discover && self.discover_search_active() {
            self.clear_discover_search();
            self.discover.focus = DiscoverFocus::Grid;
            return true;
        }
        self.disarm_discover_confirms();
        false
    }

    // ---- Seerr request sheet ----

    pub fn open_seerr_request_sheet(&mut self, media_type: &str, tmdb_id: i64) {
        let Some(kind) = seerr_kind(media_type) else {
            return;
        };
        if tmdb_id <= 0 {
            return;
        }
        let key = (kind.to_string(), tmdb_id);
        let pending = self.discover.pending_requests.contains(&key);
        let previous_gen = self.seerr_sheet.detail_gen.max(self.discover.detail_gen);
        let sheet = SeerrRequestSheetState {
            // A reopened sheet observes the reservation but does not own its completion.
            attempt: 0,
            detail_gen: previous_gen.wrapping_add(1),
            open: true,
            submitting: pending,
            ..Default::default()
        };
        self.seerr_sheet = sheet;
        self.dialog = Some(Dialog::SeerrRequest {
            media_type: kind.to_string(),
            tmdb_id,
        });
        self.send(DaemonReq::FetchSeerrDetail {
            media_type: kind.to_string(),
            tmdb_id,
            r#gen: self.seerr_sheet.detail_gen,
        });
        if self.discover.status.is_none() || self.discover.status_error.is_some() {
            self.send(DaemonReq::FetchSeerrStatus);
        }
    }

    pub fn refresh_seerr_sheet_detail(&mut self) {
        if !self.seerr_sheet.open {
            return;
        }
        let Some(Dialog::SeerrRequest {
            media_type,
            tmdb_id,
        }) = self.dialog.clone()
        else {
            return;
        };
        let Some(kind) = seerr_kind(&media_type) else {
            return;
        };
        self.seerr_sheet.detail_gen = self
            .seerr_sheet
            .detail_gen
            .max(self.discover.detail_gen)
            .wrapping_add(1);
        let r#gen = self.seerr_sheet.detail_gen;
        self.send(DaemonReq::FetchSeerrDetail {
            media_type: kind.to_string(),
            tmdb_id,
            r#gen,
        });
    }

    fn apply_sheet_detail(&mut self, result: Result<SeerrDetailReply, String>) {
        match result {
            Ok(boxed) => {
                let (detail, profiles, profiles_error) = *boxed;
                self.request_seerr_art(detail.poster_path.as_deref(), "w185");
                let is_tv = matches!(
                    &self.dialog,
                    Some(Dialog::SeerrRequest { media_type, .. })
                        if seerr_kind(media_type) == Some("tv")
                );
                let was_load_failed =
                    self.seerr_sheet.error.is_some() && self.seerr_sheet.detail.is_none();
                let eligible = if is_tv {
                    seerr_allowed_seasons(&detail)
                } else {
                    BTreeSet::new()
                };
                let keep = self
                    .seerr_sheet
                    .server_id
                    .zip(self.seerr_sheet.profile_id)
                    .filter(|(s, p)| {
                        profiles
                            .iter()
                            .any(|o| o.server_id == *s && o.profile_id == *p)
                    });
                let picked = keep.or_else(|| {
                    let defaults: Vec<_> = profiles.iter().filter(|p| p.is_default).collect();
                    (defaults.len() == 1).then(|| (defaults[0].server_id, defaults[0].profile_id))
                });
                self.seerr_sheet.server_id = picked.map(|p| p.0);
                self.seerr_sheet.profile_id = picked.map(|p| p.1);
                if !self.seerr_sheet.seeded {
                    self.seerr_sheet.selected_seasons = eligible.clone();
                    self.seerr_sheet.seeded = true;
                } else {
                    self.seerr_sheet
                        .selected_seasons
                        .retain(|n| eligible.contains(n));
                }
                self.seerr_sheet.profiles = profiles;
                self.seerr_sheet.profiles_error = profiles_error;
                self.seerr_sheet.detail = Some(detail);
                if was_load_failed {
                    self.seerr_sheet.error = None;
                }
            }
            Err(reason) => {
                self.seerr_sheet.detail = None;
                self.seerr_sheet.profiles.clear();
                self.seerr_sheet.profiles_error = None;
                self.seerr_sheet.error = Some(reason);
            }
        }
    }

    #[allow(dead_code, reason = "used by the request sheet in stage 2D")]
    pub fn submit_seerr_request(&mut self, _tx: &mut Tx) {
        let Some(Dialog::SeerrRequest {
            media_type,
            tmdb_id,
        }) = self.dialog.clone()
        else {
            return;
        };
        let Some(kind) = seerr_kind(&media_type) else {
            return;
        };
        if tmdb_id <= 0 {
            return;
        }
        let key = (kind.to_string(), tmdb_id);
        if self.discover.pending_requests.contains(&key) || self.seerr_sheet.submitting {
            return;
        }
        let Some(detail) = self.seerr_sheet.detail.as_ref() else {
            self.seerr_sheet.error = Some("Details are not loaded yet.".into());
            return;
        };
        if detail.id != tmdb_id
            || seerr_kind(&detail.media_type) != Some(kind)
            || self.seerr_sheet.profiles_error.is_some()
        {
            self.seerr_sheet.error = Some("Refresh the title and quality profiles.".into());
            return;
        }
        if self
            .discover
            .status
            .as_ref()
            .is_some_and(|s| !s.active || s.seerr_user_id.is_none())
        {
            self.seerr_sheet.error =
                Some("Connect a linked Seerr account to request this title.".into());
            return;
        }
        let Some(profile) = self
            .seerr_sheet
            .profile()
            .filter(|p| p.server_id >= 0 && p.profile_id > 0)
        else {
            self.seerr_sheet.error = Some("Choose a quality profile.".into());
            return;
        };
        let (server_id, profile_id) = (profile.server_id, profile.profile_id);
        if kind == "movie" {
            if detail.media_status == Some(5) || detail.jellyfin_media_id.is_some() {
                self.seerr_sheet.error = Some("This movie is already available.".into());
                return;
            }
            if !matches!(detail.media_status, None | Some(1))
                || detail
                    .requests
                    .iter()
                    .any(|r| !matches!(r.request_status, 3..=5))
            {
                self.seerr_sheet.error = Some("This movie is already requested.".into());
                return;
            }
        }
        let seasons = if kind == "tv" {
            let eligible = seerr_allowed_seasons(detail);
            let chosen: BTreeSet<i32> = self
                .seerr_sheet
                .selected_seasons
                .iter()
                .copied()
                .filter(|n| *n > 0 && eligible.contains(n))
                .collect();
            if chosen.is_empty() {
                self.seerr_sheet.error = Some("Select a season.".into());
                return;
            }
            if chosen.len() != self.seerr_sheet.selected_seasons.len() {
                self.seerr_sheet.selected_seasons = chosen;
                self.seerr_sheet.error =
                    Some("Some selected seasons are no longer available.".into());
                return;
            }
            Some(chosen.into_iter().collect::<Vec<_>>())
        } else {
            None
        };
        let req = SeerrCreateRequest {
            media_type: kind.to_string(),
            tmdb_id,
            seasons,
            server_id: Some(server_id),
            profile_id: Some(profile_id),
            root_folder: None,
        };
        self.discover.next_attempt = self.discover.next_attempt.wrapping_add(1);
        let attempt = self.discover.next_attempt;
        self.seerr_sheet.attempt = attempt;
        self.seerr_sheet.submitting = true;
        self.seerr_sheet.error = None;
        self.discover.pending_requests.insert(key.clone());
        self.discover.pending_attempts.insert(key, attempt);
        self.send(DaemonReq::SeerrSubmitRequest { req, attempt });
    }

    #[allow(dead_code, reason = "used by request rows in stage 2D")]
    pub fn cancel_seerr_request(&mut self, request_id: i64) {
        if self.discover.cancelling.contains(&request_id)
            || self.discover.requests_error.is_some()
            || self.discover.status_error.is_some()
            || self.discover.requests_loading
            || !self.discover.status.as_ref().is_some_and(|s| s.active)
        {
            return;
        }
        let Some(row) = self
            .discover
            .requests
            .iter()
            .find(|r| r.id == request_id)
            .cloned()
        else {
            return;
        };
        let Some(linked) = self.discover.status.as_ref().and_then(|s| s.seerr_user_id) else {
            return;
        };
        if !row.can_remove
            || row.media_status == Some(5)
            || !matches!(row.request_status, 1 | 2)
            || row.requested_by_id != Some(linked)
        {
            return;
        }
        self.discover.cancel_confirm.remove(&request_id);
        self.discover.cancelling.insert(request_id);
        self.send(DaemonReq::SeerrCancelRequest { request_id });
    }

    fn refresh_active_peek(&mut self) {
        if self.discover.peek_open && self.discover.peek_subject.is_some() {
            self.fetch_discover_peek_detail();
        }
    }

    // ---- Seerr artwork ----

    #[allow(dead_code, reason = "used by Discover cards in stage 2D")]
    pub fn request_seerr_art(&mut self, raw_path: Option<&str>, size: &str) {
        let Some((filename, key)) = seerr_image_key(raw_path, size) else {
            return;
        };
        if self.artwork.contains_key(&key) || self.artwork_inflight.contains(&key) {
            return;
        }
        self.artwork_inflight.insert(key.clone());
        self.send(DaemonReq::FetchSeerrImage {
            cache_key: key,
            size: size.to_string(),
            filename,
        });
    }

    #[allow(dead_code, reason = "used by Discover cards in stage 2D")]
    pub fn get_seerr_art(&self, raw_path: Option<&str>, size: &str) -> Option<&Image> {
        let (_, key) = seerr_image_key(raw_path, size)?;
        self.artwork.get(&key)
    }

    #[allow(dead_code, reason = "used by Discover cards in stage 2D")]
    pub fn seerr_ambient_tint(&self, raw_path: Option<&str>, size: &str) -> Option<Color> {
        let (_, key) = seerr_image_key(raw_path, size)?;
        self.ambient_tints.get(&key).copied()
    }

    fn handle_seerr_status(&mut self, result: Result<SeerrStatus, String>) {
        match result {
            Ok(status) => {
                let owner = self.discover.status.as_ref().and_then(|s| s.seerr_user_id);
                if owner != status.seerr_user_id {
                    self.disarm_discover_confirms();
                }
                self.discover.status = Some(status);
                self.discover.status_error = None;
            }
            Err(reason) => self.discover.status_error = Some(reason),
        }
    }

    fn handle_seerr_discover(&mut self, r#gen: u64, result: Result<SeerrDiscoverPayload, String>) {
        if r#gen != self.discover.discover_gen {
            return;
        }
        self.discover.loading = false;
        match result {
            Ok(payload) => {
                self.handle_seerr_status(Ok(payload.status.clone()));
                self.discover.payload = Some(payload);
                self.discover.error = None;
                self.reconcile_discover_selection();
                if self.discover.peek_open {
                    self.sync_discover_peek();
                }
            }
            Err(reason) => self.discover.error = Some(reason),
        }
    }

    fn handle_seerr_local(&mut self, r#gen: u64, local: Vec<MediaItem>) {
        if r#gen != self.discover.search_gen {
            return;
        }
        self.discover.search_local = local;
        self.reconcile_discover_selection();
        self.select_discover_title();
    }

    fn select_discover_title(&mut self) {
        if self.route != Route::Discover
            || self.discover.tab != DiscoverTab::Discover
            || self.discover.peek_open
            || self.discover.grid_selected != 0
        {
            return;
        }
        let query = self.discover.search.query().trim().to_lowercase();
        let local = self.discover_filtered_local();
        if query.is_empty() || local.iter().any(|item| title_rank(&item.name, &query) < 3) {
            return;
        }
        if let Some((index, _)) = self
            .discover_filtered_results()
            .iter()
            .enumerate()
            .map(|(i, sr)| (i, title_rank(&sr.title, &query)))
            .filter(|&(_, rank)| rank <= 1)
            .min_by_key(|&(_, rank)| rank)
        {
            self.discover.grid_selected = local.len() + index;
            self.queue_discover_vertical();
        }
    }

    fn handle_seerr_search(&mut self, r#gen: u64, result: Result<Vec<SeerrSearchResult>, String>) {
        if r#gen != self.discover.search_gen {
            return;
        }
        self.discover.search_loading = false;
        match result {
            Ok(rows) => {
                self.discover.search_results = rows;
                self.discover.search_error = None;
                self.reconcile_discover_selection();
                self.select_discover_title();
                if self.discover.peek_open {
                    self.sync_discover_peek();
                }
            }
            Err(reason) => {
                self.discover.search_results.clear();
                self.discover.search_error = Some(reason);
                self.reconcile_discover_selection();
            }
        }
    }

    fn handle_seerr_detail(
        &mut self,
        media_type: String,
        tmdb_id: i64,
        r#gen: u64,
        result: Result<SeerrDetailReply, String>,
    ) {
        let kind = seerr_kind(&media_type);
        let sheet_matches = self.seerr_sheet.open
            && r#gen == self.seerr_sheet.detail_gen
            && matches!(
                &self.dialog,
                Some(Dialog::SeerrRequest { media_type: m, tmdb_id: t })
                    if seerr_kind(m) == kind && *t == tmdb_id
            );
        if sheet_matches {
            self.apply_sheet_detail(result);
            return;
        }
        let peek_matches = r#gen == self.discover.detail_gen
            && self
                .discover
                .peek_subject
                .as_ref()
                .is_some_and(|(m, t)| seerr_kind(m) == kind && *t == tmdb_id);
        if !peek_matches {
            return;
        }
        match result {
            Ok(boxed) => {
                let (detail, profiles, profiles_error) = *boxed;
                self.discover.peek_detail = Some(detail);
                self.discover.peek_profiles = profiles;
                self.discover.peek_profiles_error = profiles_error;
                self.discover.peek_error = None;
            }
            Err(reason) => {
                self.discover.peek_detail = None;
                self.discover.peek_profiles.clear();
                self.discover.peek_profiles_error = None;
                self.discover.peek_error = Some(reason);
            }
        }
        let count = self.discover_peek_actions().len();
        self.discover.peek_action_btn = if count == 0 {
            0
        } else {
            self.discover.peek_action_btn.min(count - 1)
        };
    }

    fn handle_seerr_requests(&mut self, r#gen: u64, result: Result<Vec<SeerrRequestItem>, String>) {
        if r#gen != self.discover.requests_gen {
            return;
        }
        self.discover.requests_loading = false;
        match result {
            Ok(rows) => {
                let old_selected_id = self.discover_selected_result_request().map(|row| row.id);
                let old_rows: HashMap<i64, SeerrRequestItem> = self
                    .discover
                    .requests
                    .iter()
                    .map(|row| (row.id, row.clone()))
                    .collect();
                let keep: HashSet<i64> = rows
                    .iter()
                    .filter_map(|row| {
                        old_rows.get(&row.id).and_then(|old| {
                            (old.tmdb_id == row.tmdb_id
                                && old.media_type == row.media_type
                                && old.request_status == row.request_status
                                && old.media_status == row.media_status
                                && old.requested_by_id == row.requested_by_id
                                && old.can_remove == row.can_remove
                                && old.jellyfin_media_id == row.jellyfin_media_id)
                                .then_some(row.id)
                        })
                    })
                    .collect();
                self.discover.cancel_confirm.retain(|id, state| {
                    if keep.contains(id) {
                        true
                    } else {
                        state.disarm();
                        false
                    }
                });
                let present: HashSet<i64> = rows.iter().map(|row| row.id).collect();
                self.discover.cancelling.retain(|id| present.contains(id));
                self.discover.requests = rows;
                self.discover.requests_error = None;
                let filtered = self.discover_filtered_requests();
                if let Some(pos) =
                    old_selected_id.and_then(|id| filtered.iter().position(|row| row.id == id))
                {
                    self.discover.request_selected = pos;
                } else if filtered.is_empty() {
                    self.discover.request_selected = 0;
                } else {
                    self.discover.request_selected =
                        self.discover.request_selected.min(filtered.len() - 1);
                }
            }
            Err(reason) => {
                self.disarm_discover_confirms();
                self.discover.requests_error = Some(reason);
            }
        }
    }

    fn handle_seerr_submitted(
        &mut self,
        media_type: String,
        tmdb_id: i64,
        attempt: u64,
        result: Result<SeerrRequestSummary, String>,
        tx: &mut Tx,
    ) {
        let Some(kind) = seerr_kind(&media_type) else {
            return;
        };
        let key = (kind.to_string(), tmdb_id);
        match self.discover.pending_attempts.get(&key).copied() {
            Some(current) if current != attempt => return,
            Some(_) => {}
            None if self.discover.pending_requests.contains(&key) => {}
            None => return,
        }
        self.discover.pending_requests.remove(&key);
        self.discover.pending_attempts.remove(&key);
        let same_title = self.seerr_sheet.open
            && matches!(
                &self.dialog,
                Some(Dialog::SeerrRequest { media_type: m, tmdb_id: t })
                    if seerr_kind(m) == Some(kind) && *t == tmdb_id
            );
        let sheet_matches = same_title && self.seerr_sheet.attempt == attempt;
        if same_title {
            self.seerr_sheet.submitting = false;
        }
        match result {
            Ok(_summary) => {
                if sheet_matches {
                    let attempt_counter = self.seerr_sheet.attempt;
                    self.seerr_sheet = SeerrRequestSheetState {
                        attempt: attempt_counter,
                        detail_gen: self.seerr_sheet.detail_gen.wrapping_add(1),
                        ..Default::default()
                    };
                    self.dialog = None;
                }
                self.toast("Request submitted", None, tx);
                self.handle_seerr_updated();
            }
            Err(reason) => {
                if sheet_matches {
                    self.seerr_sheet.error = Some(reason.clone());
                } else {
                    self.toast("Request failed", Some(reason.clone()), tx);
                }
                let lower = reason.to_ascii_lowercase();
                if lower.contains("already") || lower.contains("conflict") || reason.contains("409")
                {
                    self.load_seerr_requests();
                    self.load_seerr_discover(true);
                    self.refresh_active_peek();
                    if sheet_matches {
                        self.refresh_seerr_sheet_detail();
                    }
                }
            }
        }
    }

    fn handle_seerr_cancelled(&mut self, request_id: i64, result: Result<(), String>, tx: &mut Tx) {
        self.discover.cancelling.remove(&request_id);
        self.discover.cancel_confirm.remove(&request_id);
        match result {
            Ok(()) => {
                self.discover.requests.retain(|row| row.id != request_id);
                let filtered = self.discover_filtered_requests();
                if filtered.is_empty() {
                    self.discover.request_selected = 0;
                } else {
                    self.discover.request_selected =
                        self.discover.request_selected.min(filtered.len() - 1);
                }
                self.toast("Request cancelled", None, tx);
                self.handle_seerr_updated();
            }
            Err(reason) => {
                self.toast("Couldn't cancel request", Some(reason), tx);
                self.load_seerr_requests();
            }
        }
    }

    fn handle_seerr_updated(&mut self) {
        self.refresh_discover_search();
        self.load_seerr_discover(true);
        self.load_seerr_requests();
        self.refresh_active_peek();
        if matches!(self.dialog, Some(Dialog::SeerrRequest { .. })) && self.seerr_sheet.open {
            self.refresh_seerr_sheet_detail();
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

    // ---- Video settings, chapter markers, previews & favorites ----

    /// Flips chapter markers for the current playback until the next load.
    pub fn toggle_chapter_markers(&mut self) {
        self.show_chapter_markers = !self.show_chapter_markers;
        self.chapter_markers_live = true;
    }

    fn effective_shader_preset(&self, item: &MediaItem) -> ShaderPreset {
        let playback = &self.config.playback;
        if playback.auto_anime4k && is_anime_content(item) {
            ShaderPreset::Anime4kA
        } else {
            playback.shader_preset
        }
    }

    pub fn set_shader_preset(&mut self, preset: ShaderPreset) {
        if let Some(ref player) = self.player {
            player.send(PlayerCmd::SetShaderPreset(preset));
        }
        self.playback.shader_preset = preset;
    }

    pub fn set_tone_mapping(&mut self, mode: ToneMapping) {
        if let Some(ref player) = self.player {
            player.send(PlayerCmd::SetToneMapping(mode));
        }
        self.playback.hdr_tone_mapping = mode;
    }

    fn preview_item_id(&self) -> Option<&str> {
        self.active_item
            .as_ref()
            .map(|item| item.id.as_str())
            .or_else(|| {
                self.playback
                    .item_id
                    .as_deref()
                    .filter(|_| self.playback.active)
            })
    }

    fn clear_previews(&mut self) {
        self.preview_thumbs.clear();
        self.preview_inflight.clear();
        self.preview_failed.clear();
    }

    /// Quantizes a timeline position to the daemon's preview buckets: 5s for titles up to 35
    /// minutes, 10s for longer ones.
    #[allow(dead_code, reason = "used by the player timeline preview card")]
    pub fn preview_bucket_secs(&self, secs: f64) -> u64 {
        let runtime = self
            .active_item
            .as_ref()
            .map(|item| item.runtime_secs)
            .filter(|runtime| *runtime > 0.0)
            .unwrap_or(self.playback.duration_secs);
        let step = if runtime > 0.0 && runtime <= 2100.0 {
            5
        } else {
            10
        };
        if !secs.is_finite() {
            return 0;
        }
        secs as u64 / step * step
    }

    #[allow(dead_code, reason = "used by the player timeline preview card")]
    pub fn request_preview(&mut self, secs: f64) {
        let Some(item_id) = self.preview_item_id().map(str::to_owned) else {
            return;
        };
        let bucket_secs = self.preview_bucket_secs(secs);
        let key = (item_id, bucket_secs);
        if self.preview_inflight.len() >= PREVIEW_CAP
            || self.preview_thumbs.contains_key(&key)
            || self.preview_failed.contains(&key)
            || !self.preview_inflight.insert(key.clone())
        {
            return;
        }
        self.send(DaemonReq::FetchPreview {
            item_id: key.0,
            bucket_secs: key.1,
        });
    }

    /// The cached frame nearest `secs` for the active title, when one is within 15s.
    #[allow(dead_code, reason = "used by the player timeline preview card")]
    pub fn get_preview(&self, secs: f64) -> Option<&Image> {
        if !secs.is_finite() {
            return None;
        }
        let item_id = self.preview_item_id()?;
        let bucket = self.preview_bucket_secs(secs);
        self.preview_thumbs
            .iter()
            .filter(|((id, t), _)| id == item_id && (*t as f64 - secs).abs() <= 15.0)
            .min_by(|((_, a), _), ((_, b), _)| {
                (*a != bucket).cmp(&(*b != bucket)).then_with(|| {
                    (*a as f64 - secs)
                        .abs()
                        .total_cmp(&(*b as f64 - secs).abs())
                })
            })
            .map(|(_, image)| image)
    }

    fn set_favorite_in(items: &mut [MediaItem], item_id: &str, favorite: bool) {
        for item in items {
            if item.id == item_id {
                item.is_favorite = favorite;
            }
        }
    }

    fn set_favorite_in_detail(
        detail: &mut Option<ItemDetailPayload>,
        item_id: &str,
        favorite: bool,
    ) {
        let Some(detail) = detail else { return };
        Self::set_favorite_in(std::slice::from_mut(&mut detail.item), item_id, favorite);
        Self::set_favorite_in(&mut detail.seasons, item_id, favorite);
        Self::set_favorite_in(&mut detail.episodes, item_id, favorite);
        if let Some(next) = &mut detail.next_episode {
            Self::set_favorite_in(std::slice::from_mut(next), item_id, favorite);
        }
        Self::set_favorite_in(&mut detail.similar, item_id, favorite);
    }

    /// Flips a title's favorite state everywhere it is shown and tells the daemon.
    pub fn toggle_favorite(&mut self, item_id: String, current: bool, tx: &mut Tx) {
        let favorite = !current;
        if let Some(home) = &mut self.home {
            if let Some(hero) = &mut home.hero {
                Self::set_favorite_in(std::slice::from_mut(hero), &item_id, favorite);
            }
            Self::set_favorite_in(&mut home.continue_watching, &item_id, favorite);
            Self::set_favorite_in(&mut home.next_up, &item_id, favorite);
            Self::set_favorite_in(&mut home.recently_added, &item_id, favorite);
            Self::set_favorite_in(&mut home.from_requests, &item_id, favorite);
            Self::set_favorite_in(&mut home.favorites, &item_id, favorite);
        }
        for items in self.library_items.values_mut() {
            Self::set_favorite_in(items, &item_id, favorite);
        }
        Self::set_favorite_in(&mut self.search_local, &item_id, favorite);
        Self::set_favorite_in(&mut self.discover.search_local, &item_id, favorite);
        Self::set_favorite_in_detail(&mut self.detail, &item_id, favorite);
        Self::set_favorite_in_detail(&mut self.peek_detail, &item_id, favorite);
        if let Some(person) = &mut self.person {
            Self::set_favorite_in(&mut person.items, &item_id, favorite);
        }
        if let Some(studio) = &mut self.studio {
            Self::set_favorite_in(&mut studio.items, &item_id, favorite);
        }
        if let Some(active) = &mut self.active_item {
            Self::set_favorite_in(std::slice::from_mut(active), &item_id, favorite);
        }
        self.send(DaemonReq::SetFavorite { item_id, favorite });
        self.toast(
            if favorite {
                "Added to favorites"
            } else {
                "Removed from favorites"
            },
            None,
            tx,
        );
    }

    // ---- Spatial Keyboard Selection Helpers ----

    /// Returns the items of each active Home shelf in vertical order (after shelf 0 = Hero).
    pub fn home_shelf_items(&self, shelf_idx: usize) -> &[MediaItem] {
        let Some(ref h) = self.home else { return &[] };
        match shelf_idx {
            1 => &h.continue_watching,
            2 => &h.next_up,
            3 => &h.recently_added,
            HOME_FROM_REQUESTS => &h.from_requests,
            _ => &[],
        }
    }

    fn home_shelf_key(shelf_idx: usize) -> &'static str {
        match shelf_idx {
            1 => "continue-watching",
            2 => "next-up",
            HOME_FROM_REQUESTS => "from-requests",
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
            Route::Discover => self.reveal_discover_selection(delay),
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
                let smooth = reveal.viewport.starts_with("disc");
                if smooth || (to - offset).abs() <= 2.0 * pos.viewport[axis] {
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

    fn home_nonempty_shelves(&self) -> Vec<usize> {
        [0, 1, 2, HOME_FROM_REQUESTS, HOME_QUEUE, 3]
            .into_iter()
            .filter(|&shelf| match shelf {
                0 => self.home.as_ref().is_some_and(|home| home.hero.is_some()),
                _ => self.home_row_len(shelf) > 0,
            })
            .collect()
    }

    pub fn move_selection(&mut self, dx: isize, dy: isize) -> bool {
        match self.route.clone() {
            Route::Home => {
                let valid_shelves = self.home_nonempty_shelves();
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
                        self.detail_action_btn = self
                            .detail_action_btn
                            .saturating_add_signed(dx)
                            .min(self.detail_action_count() - 1);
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
            Route::Detail(_) if self.detail_actions_focus => self.activate_detail_action(id),
            Route::Detail(_) | Route::Queue | Route::Downloads => self.play_item(id, None),
            _ => return false,
        }
        true
    }

    pub fn detail_action_count(&self) -> usize {
        5 + usize::from(
            self.detail
                .as_ref()
                .and_then(|d| series_tmdb_id(&d.item))
                .is_some(),
        )
    }

    fn activate_detail_action(&mut self, target_id: String) {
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
            5 => {
                if let Some(id) = series_tmdb_id(item) {
                    self.open_seerr_request_sheet("tv", id);
                }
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
        // Follow the configured default until a live toggle claims this playback.
        if !self.chapter_markers_live
            && self.show_chapter_markers != self.config.playback.show_chapter_markers
        {
            self.show_chapter_markers = self.config.playback.show_chapter_markers;
            changed = true;
        }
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
        if self.route == Route::Discover {
            let now = tx.clock();
            for state in self.discover.cancel_confirm.values_mut() {
                if state.tick(now) {
                    changed = true;
                }
            }
        }
        if self.discover.request_filter != self.discover.last_request_filter {
            self.discover.last_request_filter = self.discover.request_filter;
            self.discover.request_selected = 0;
            self.disarm_discover_confirms();
            changed = true;
        }
        if self.route == Route::Discover {
            let query = self.discover.search.query().trim().to_string();
            if query != self.discover.search_query_sent {
                self.dispatch_discover_search(&query);
                changed = true;
            }
            let count = self.discover_request_count(self.discover.request_filter);
            let clamped = if count == 0 {
                0
            } else {
                self.discover.request_selected.min(count - 1)
            };
            if self.discover.request_selected != clamped {
                self.discover.request_selected = clamped;
                changed = true;
            }
        }
        let sheet_visible = matches!(self.dialog, Some(Dialog::SeerrRequest { .. }));
        if self.seerr_sheet.open && !sheet_visible {
            let attempt = self.seerr_sheet.attempt;
            let detail_gen = self.seerr_sheet.detail_gen.wrapping_add(1);
            self.seerr_sheet = SeerrRequestSheetState {
                attempt,
                detail_gen,
                ..Default::default()
            };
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
                self.search_seerr_error = None;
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
            self.search_seerr_error = None;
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
                    for it in h.from_requests.iter().chain(h.favorites.iter()).take(16) {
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
                    seerr_error,
                } => {
                    if !self.palette.is_open() || query != self.palette_query_sent {
                        continue;
                    }
                    self.search_local = local;
                    self.search_seerr = seerr;
                    self.search_seerr_error = seerr_error;
                }
                DaemonResp::SeerrStatus(result) => self.handle_seerr_status(result),
                DaemonResp::SeerrDiscover { r#gen, result } => {
                    self.handle_seerr_discover(r#gen, result)
                }
                DaemonResp::SeerrLocal { r#gen, local } => self.handle_seerr_local(r#gen, local),
                DaemonResp::SeerrSearch { r#gen, result } => {
                    self.handle_seerr_search(r#gen, result)
                }
                DaemonResp::SeerrDetail {
                    media_type,
                    tmdb_id,
                    r#gen,
                    result,
                } => self.handle_seerr_detail(media_type, tmdb_id, r#gen, result),
                DaemonResp::SeerrRequests { r#gen, result } => {
                    self.handle_seerr_requests(r#gen, result)
                }
                DaemonResp::SeerrRequestSubmitted {
                    media_type,
                    tmdb_id,
                    attempt,
                    result,
                } => self.handle_seerr_submitted(media_type, tmdb_id, attempt, result, tx),
                DaemonResp::SeerrRequestCancelled { request_id, result } => {
                    self.handle_seerr_cancelled(request_id, result, tx)
                }
                DaemonResp::SeerrUpdated => self.handle_seerr_updated(),
                DaemonResp::HomeUpdated => self.send(DaemonReq::FetchHome),
                DaemonResp::SeerrArrived { item_id, title, .. } => {
                    self.toast(
                        format!("{title} arrived in your library"),
                        Some("Ready to watch in Home → From your requests".into()),
                        tx,
                    );
                    self.last_arrived_item_id = Some(item_id);
                    self.refresh_catalog_views();
                    changed = true;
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
                    // A new load starts with a clean preview cache and the configured marker
                    // default, dropping any live override from the previous playback.
                    self.clear_previews();
                    self.chapter_markers_live = false;
                    self.show_chapter_markers = self.config.playback.show_chapter_markers;
                    let shader_preset = self.effective_shader_preset(&item);
                    let tone_mapping = self.config.playback.hdr_tone_mapping;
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
                        player.send(PlayerCmd::SetShaderPreset(shader_preset));
                        player.send(PlayerCmd::SetToneMapping(tone_mapping));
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
                    self.last_skip_undo = None;
                    self.suppressed_segments.clear();
                    self.skip_pill_segment = None;
                    self.skip_pill_visible = false;
                    self.scrub_preview_secs = None;
                    self.rewind_cue_banner = None;
                    self.rewind_origin_text = None;
                    self.playback.clip_mark_in = None;
                    self.playback.clip_mark_out = None;
                    self.playback.shader_preset = shader_preset;
                    self.playback.hdr_tone_mapping = tone_mapping;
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
                DaemonResp::PreviewLoaded {
                    item_id,
                    bucket_secs,
                    image,
                } => {
                    let current = self.preview_item_id() == Some(item_id.as_str());
                    let key = (item_id, bucket_secs);
                    if self.preview_inflight.remove(&key) && current {
                        self.preview_failed.remove(&key);
                        if self.preview_thumbs.len() >= PREVIEW_CAP
                            && let Some(victim) = self
                                .preview_thumbs
                                .keys()
                                .max_by_key(|(_, t)| t.abs_diff(bucket_secs))
                                .cloned()
                        {
                            self.preview_thumbs.remove(&victim);
                        }
                        self.preview_thumbs.insert(key, image);
                    }
                }
                DaemonResp::PreviewFailed {
                    item_id,
                    bucket_secs,
                } => {
                    let current = self.preview_item_id() == Some(item_id.as_str());
                    let key = (item_id, bucket_secs);
                    if self.preview_inflight.remove(&key) && current {
                        if self.preview_failed.len() >= PREVIEW_CAP
                            && let Some(victim) = self.preview_failed.iter().next().cloned()
                        {
                            self.preview_failed.remove(&victim);
                        }
                        self.preview_failed.insert(key);
                    }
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
                self.auto_skip_segment(&seg, snap.position_secs, tx);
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

        // Resize the zero-copy DMA-BUF FBO to match the physical display pixels after resize settles.
        if let Some((at, target)) = self.resize_due {
            let now = Instant::now();
            if now >= at {
                self.resize_due = None;
                if let Some(player) = &self.player
                    && target != self.player_surface_px
                {
                    player.send(PlayerCmd::Resize(target));
                    self.player_surface_px = target;
                }
            } else {
                tx.wake_after(at - now);
            }
        }
        changed |= self.poll_desktop(tx);
        changed
    }

    /// Physical pixel target for the video DMA-BUF FBO (even dimensions, 640×360..=3840×2160).
    pub fn desired_surface_px(win_w: f32, win_h: f32, scale: f32) -> [u32; 2] {
        let s = if scale.is_finite() && scale > 0.25 {
            scale
        } else {
            1.0
        };
        let even = |v: f32, lo: u32, hi: u32| -> u32 {
            let px = (v * s).round().clamp(lo as f32, hi as f32) as u32;
            (px & !1).max(lo)
        };
        [even(win_w, 640, 3840), even(win_h, 360, 2160)]
    }

    pub fn note_viewport(&mut self, w: f32, h: f32, scale: f32, tx: &mut Tx) {
        self.win_w = w;
        self.win_h = h;
        self.win_scale = scale;
        let target = Self::desired_surface_px(w, h, scale);
        if self.player.is_some() && target != self.player_surface_px {
            let wait = Duration::from_millis(120);
            self.resize_due = Some((Instant::now() + wait, target));
            tx.wake_after(wait);
        }
    }

    /// Refreshes Home plus whichever catalog/Discover view is currently open after a daemon sync.
    pub fn refresh_catalog_views(&mut self) {
        self.send(DaemonReq::FetchHome);
        match self.route.clone() {
            Route::Library(id) => {
                self.send(DaemonReq::FetchLibrary {
                    library_id: id,
                    unwatched: self.library_unwatched,
                    favorites: self.library_favorites,
                    sort: self.library_sort.clone(),
                    filter: self.search_bar.query().to_string(),
                });
                if let Some(peek) = self.peek_item_id.clone() {
                    self.send(DaemonReq::FetchDetail(peek));
                }
            }
            Route::Detail(id) => self.send(DaemonReq::FetchDetail(id)),
            Route::Person(name) => self.send(DaemonReq::FetchPerson(name)),
            Route::Studio(name) => self.send(DaemonReq::FetchStudio(name)),
            Route::Discover => {
                self.load_seerr_discover(false);
                self.load_seerr_requests();
            }
            _ => {}
        }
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
                    favorites: self.library_favorites,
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

    fn seek_absolute(&mut self, secs: f64) {
        #[cfg(test)]
        self.seek_cmds.push(secs);
        if let Some(ref p) = self.player {
            p.send(PlayerCmd::SeekAbsolute(secs));
        }
    }

    fn skip_segment(&mut self, seg: &MediaSegment, from_secs: f64, tx: &mut Tx) -> bool {
        let Some(item) = &self.active_item else {
            return false;
        };
        self.last_skipped_seg_id = Some(seg.id.clone());
        self.last_skip_undo = Some(SkipUndo {
            item_id: item.id.clone(),
            segment_id: seg.id.clone(),
            kind: seg.kind.clone(),
            from_secs,
            at: Instant::now(),
        });
        self.seek_absolute(seg.end_secs);
        self.toast(
            format!(
                "skipped {} · Backspace to undo",
                seg.kind.to_ascii_lowercase()
            ),
            None,
            tx,
        );
        true
    }

    /// Skips `seg` automatically when playback policy asks for it. Segments the viewer undid
    /// stay put for this load.
    pub(crate) fn auto_skip_segment(
        &mut self,
        seg: &MediaSegment,
        from_secs: f64,
        tx: &mut Tx,
    ) -> bool {
        let should_auto = match seg.kind.as_str() {
            "Intro" | "Recap" => self.config.playback.auto_skip_intro,
            "Outro" | "Preview" => self.config.playback.auto_skip_outro,
            "Sponsor" | "SelfPromo" | "Interaction" => self.config.playback.sponsorblock_enabled,
            _ => false,
        };
        if !should_auto
            || self.suppressed_segments.contains(&seg.id)
            || self.last_skipped_seg_id.as_deref() == Some(&seg.id)
        {
            return false;
        }
        self.skip_segment(seg, from_secs, tx)
    }

    pub fn skip_active_segment(&mut self, tx: &mut Tx) {
        if let Some(seg) = self.active_segment_at(self.playback.position_secs).cloned() {
            self.skip_segment(&seg, self.playback.position_secs, tx);
        }
    }

    /// Takes back the last skip within 15 seconds of this item. False when there is nothing to
    /// undo, it expired, or another title has loaded since.
    pub fn undo_last_skip(&mut self, tx: &mut Tx) -> bool {
        let Some(undo) = self.last_skip_undo.take() else {
            return false;
        };
        let same_item = self
            .active_item
            .as_ref()
            .is_some_and(|i| i.id == undo.item_id);
        if !same_item || undo.at.elapsed() > SKIP_UNDO_TTL {
            return false;
        }
        self.suppressed_segments.insert(undo.segment_id);
        self.last_skipped_seg_id = None;
        self.seek_absolute(undo.from_secs);
        self.touch_hud();
        self.toast(
            format!("returned before {}", undo.kind.to_ascii_lowercase()),
            None,
            tx,
        );
        true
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
        let subtitle_index = self.playback.active_sub_jf_index.or_else(|| {
            let mpv_id = self.playback.subtitle_index?;
            runefin_core::tracks::TrackMap::resolve(&item.streams, &self.playback.tracks, &[])
                .jf_index("sub", mpv_id)
        });
        let burn_subs = subtitle_index.is_some();
        let audio_index = self.playback.active_audio_jf_index.or_else(|| {
            let mpv_id = self.playback.audio_index?;
            runefin_core::tracks::TrackMap::resolve(&item.streams, &self.playback.tracks, &[])
                .jf_index("audio", mpv_id)
        });
        let sub_delay_secs = burn_subs.then_some(self.playback.sub_delay_secs);
        self.send(DaemonReq::ExportClip(ClipExportRequest {
            item_id: item.id.clone(),
            start_secs: start,
            end_secs: end,
            burn_subs,
            subtitle_index,
            audio_index,
            sub_delay_secs,
            upload_zipline,
        }));
        self.toast(
            match (burn_subs, upload_zipline) {
                (true, true) => "exporting clip with subtitles & uploading to zipline…",
                (true, false) => "exporting clip with subtitles…",
                (false, true) => "exporting clip & uploading to zipline…",
                (false, false) => "exporting clip…",
            },
            None,
            tx,
        );
    }

    fn handle_remote_command(&mut self, cmd: &serde_json::Value, tx: &mut Tx) {
        let name = cmd["cmd"].as_str().unwrap_or("");
        match name {
            "refresh_home" => self.refresh_catalog_views(),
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
            "shader" => {
                if let Ok(preset) = serde_json::from_value::<ShaderPreset>(cmd["preset"].clone()) {
                    self.set_shader_preset(preset);
                }
            }
            "tone_map" => {
                if let Ok(mode) = serde_json::from_value::<ToneMapping>(cmd["mode"].clone()) {
                    self.set_tone_mapping(mode);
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
        self.clear_previews();
        self.chapter_markers_live = false;
        self.show_chapter_markers = self.config.playback.show_chapter_markers;
        self.rewind_cue_banner = None;
        self.rewind_origin_text = None;
        self.skip_pill_segment = None;
        self.skip_pill_visible = false;
        self.last_skipped_seg_id = None;
        self.last_skip_undo = None;
        self.suppressed_segments.clear();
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

fn discover_actions_for_detail(
    detail: &SeerrDetail,
    kind: &'static str,
    tmdb_id: i64,
) -> Vec<DiscoverAction> {
    let local = detail
        .jellyfin_media_id
        .as_deref()
        .filter(|id| !id.trim().is_empty());
    if let Some(local) = local {
        let mut actions = Vec::new();
        if kind == "movie" {
            actions.push(DiscoverAction::Play);
            actions.push(DiscoverAction::OpenLocal(local.to_string()));
        } else {
            actions.push(DiscoverAction::OpenLocal(local.to_string()));
            if !seerr_allowed_seasons(detail).is_empty() {
                actions.push(DiscoverAction::RequestSeasons {
                    media_type: kind.to_string(),
                    tmdb_id,
                });
            }
        }
        return actions;
    }
    let active = matches!(detail.media_status, Some(2 | 3))
        || detail
            .requests
            .iter()
            .any(|r| matches!(r.request_status, 1 | 2));
    if detail.media_status == Some(5) {
        return vec![DiscoverAction::Refresh];
    }
    if active {
        return vec![DiscoverAction::ViewRequests {
            media_type: kind.to_string(),
            tmdb_id,
        }];
    }
    let completed = detail.requests.iter().any(|r| r.request_status == 5);
    if matches!(detail.media_status, Some(1) | None | Some(4)) && !completed {
        if kind == "tv" && detail.media_status == Some(4) {
            if seerr_allowed_seasons(detail).is_empty() {
                return vec![DiscoverAction::Refresh];
            }
            return vec![DiscoverAction::RequestSeasons {
                media_type: kind.to_string(),
                tmdb_id,
            }];
        }
        return vec![DiscoverAction::Request {
            media_type: kind.to_string(),
            tmdb_id,
        }];
    }
    vec![DiscoverAction::Refresh]
}

fn seerr_image_size_ok(size: &str) -> bool {
    matches!(size, "w185" | "w342" | "w500" | "w780" | "w1280")
}

fn seerr_image_key(raw_path: Option<&str>, size: &str) -> Option<(String, String)> {
    if !seerr_image_size_ok(size) {
        return None;
    }
    let filename = crate::client::tmdb_filename(raw_path?)?;
    let key = format!("seerr:{size}:{filename}");
    Some((filename, key))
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
        || a.shader_preset != b.shader_preset
        || a.hdr_tone_mapping != b.hdr_tone_mapping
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
                    seerr_error: None,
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
        assert!(crate::step_back(&mut app, &rune::Key::Escape, &mut tx));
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
            ..Default::default()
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
            ..Default::default()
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

    fn seerr_sr(id: i64, kind: &str, title: &str) -> SeerrSearchResult {
        SeerrSearchResult {
            id,
            media_type: kind.into(),
            title: title.into(),
            ..Default::default()
        }
    }

    #[test]
    fn discover_popular_shelves_avoid_trending_without_starving_short_feeds() {
        let mut app = App::new();
        app.discover.payload = Some(SeerrDiscoverPayload {
            trending: vec![seerr_sr(1, "movie", "First"), seerr_sr(2, "tv", "Second")],
            movies: (1..=8).map(|id| seerr_sr(id, "movie", "Movie")).collect(),
            tv: (1..=4).map(|id| seerr_sr(id, "tv", "Series")).collect(),
            ..Default::default()
        });
        let shelves = app.discover_visible_shelves();
        assert_eq!(shelves[1].items.len(), 7);
        assert_eq!(shelves[1].items[0].id, 2);
        assert_eq!(shelves[2].items.len(), 4);
    }

    #[test]
    fn discover_search_reveals_exact_title_before_prefix_and_local_credits() {
        let mut app = App::new();
        app.open_discover_search("akira");
        app.commit_discover_search();
        let generation = app.discover.search_gen;
        app.handle_seerr_local(
            generation,
            vec![MediaItem {
                id: "ran".into(),
                name: "Ran".into(),
                item_type: "Movie".into(),
                ..Default::default()
            }],
        );
        let hit = seerr_sr(149, "movie", "Akira");
        let key = discover_result_card_key(&hit, "card");
        app.handle_seerr_search(generation, Ok(vec![seerr_sr(200, "tv", "Akira Khan"), hit]));
        assert_eq!(app.discover.grid_selected, 2);
        assert!(app.scroll_reveals.iter().any(|r| r.target == key));
        assert_eq!(app.discover_selected_subject(), Some(("movie".into(), 149)));
    }

    fn seerr_season(n: i32, status: Option<i32>) -> runefin_core::models::SeerrSeason {
        runefin_core::models::SeerrSeason {
            season_number: n,
            name: format!("Season {n}"),
            episode_count: 8,
            media_status: status,
            ..Default::default()
        }
    }

    fn seerr_profile_default() -> SeerrProfileOption {
        SeerrProfileOption {
            server_id: 0,
            profile_id: 8,
            name: "Standard".into(),
            is_default: true,
            ..Default::default()
        }
    }

    #[test]
    fn discover_retains_each_shelf_and_routes_verified_targets() {
        let (mut app, requests, _) = connected();
        let mut tx = Tx::default();
        app.route = Route::Discover;
        let mut movie = seerr_sr(9, "movie", "First");
        movie.jellyfin_media_id = Some("verified".into());
        app.discover.payload = Some(SeerrDiscoverPayload {
            trending: vec![movie.clone(), movie, seerr_sr(9, "tv", "Second")],
            tv: vec![seerr_sr(4, "tv", "Third")],
            ..Default::default()
        });
        assert_eq!(app.discover_visible_shelves()[0].items.len(), 2);
        app.move_discover(1, 0, &mut tx);
        app.move_discover(0, 1, &mut tx);
        assert_eq!((app.discover.shelf, app.discover.col), (2, 0));
        app.move_discover(0, -1, &mut tx);
        assert_eq!((app.discover.shelf, app.discover.col), (0, 1));
        app.activate_discover(false, &mut tx);
        assert_eq!(
            app.dialog.take(),
            Some(Dialog::SeerrRequest {
                media_type: "tv".into(),
                tmdb_id: 9
            })
        );
        app.move_discover(-1, 0, &mut tx);
        app.activate_discover(true, &mut tx);
        assert!(requests.try_iter().any(
            |r| matches!(r, DaemonReq::DecideTracksAndPlay { item_id, .. } if item_id == "verified")
        ));
    }

    #[test]
    fn peek_and_sheet_replies_for_the_same_title_are_independent() {
        let (mut app, requests, responses) = connected();
        app.route = Route::Discover;
        app.open_discover_peek_root("movie", 7);
        app.open_seerr_request_sheet("movie", 7);
        let peek = app.discover.detail_gen;
        let sheet = app.seerr_sheet.detail_gen;
        assert_ne!(peek, sheet);
        for (r#gen, reason) in [(sheet, "sheet"), (peek, "peek")] {
            responses
                .send(DaemonResp::SeerrDetail {
                    media_type: "movie".into(),
                    tmdb_id: 7,
                    r#gen,
                    result: Err(reason.into()),
                })
                .unwrap();
        }
        app.poll(&mut Tx::default());
        assert_eq!(app.discover.peek_error.as_deref(), Some("peek"));
        assert_eq!(app.seerr_sheet.error.as_deref(), Some("sheet"));
        requests.try_iter().for_each(drop);
        responses.send(DaemonResp::SeerrUpdated).unwrap();
        app.poll(&mut Tx::default());
        assert_eq!(
            requests
                .try_iter()
                .filter(|r| matches!(r, DaemonReq::FetchSeerrDetail { .. }))
                .count(),
            2
        );
        assert_ne!(app.discover.detail_gen, app.seerr_sheet.detail_gen);
    }

    #[test]
    fn seerr_submission_is_single_flight_across_reopen() {
        let (mut app, requests, responses) = connected();
        let mut tx = Tx::default();
        app.route = Route::Discover;
        app.open_seerr_request_sheet("tv", 1399);
        let detail_gen = app.seerr_sheet.detail_gen;
        let detail = SeerrDetail {
            id: 1399,
            media_type: "tv".into(),
            title: "Severance".into(),
            media_status: Some(1),
            seasons: vec![
                seerr_season(0, None),
                seerr_season(1, Some(5)),
                seerr_season(2, Some(1)),
                seerr_season(3, Some(1)),
                seerr_season(4, Some(4)),
            ],
            requests: vec![SeerrRequestSummary {
                id: 7,
                request_status: 2,
                seasons: vec![2],
                ..Default::default()
            }],
            ..Default::default()
        };
        responses
            .send(DaemonResp::SeerrDetail {
                media_type: "tv".into(),
                tmdb_id: 1399,
                r#gen: detail_gen,
                result: Ok(Box::new((detail, vec![seerr_profile_default()], None))),
            })
            .unwrap();
        app.poll(&mut tx);
        assert_eq!(app.seerr_sheet.selected_seasons, BTreeSet::from([3]));
        assert_eq!(
            (app.seerr_sheet.server_id, app.seerr_sheet.profile_id),
            (Some(0), Some(8))
        );
        requests.try_iter().for_each(drop);

        app.submit_seerr_request(&mut tx);
        let mut attempt = 0;
        let mut posts = 0;
        for req in requests.try_iter() {
            if let DaemonReq::SeerrSubmitRequest { req, attempt: a } = req {
                posts += 1;
                attempt = a;
                assert_eq!(req.media_type, "tv");
                assert_eq!(req.tmdb_id, 1399);
                assert_eq!(req.seasons, Some(vec![3]));
                assert_eq!(req.server_id, Some(0));
                assert_eq!(req.profile_id, Some(8));
                assert!(req.root_folder.is_none());
            }
        }
        assert_eq!(posts, 1);
        assert!(app.seerr_sheet.submitting);
        assert!(app.discover.pending_requests.contains(&("tv".into(), 1399)));

        // A second press while in flight sends nothing.
        app.submit_seerr_request(&mut tx);
        assert!(
            !requests
                .try_iter()
                .any(|r| matches!(r, DaemonReq::SeerrSubmitRequest { .. }))
        );

        // Closing and reopening the same title keeps the reservation across the dismissal.
        app.dialog = None;
        app.poll(&mut tx);
        assert!(!app.seerr_sheet.submitting);
        app.open_seerr_request_sheet("tv", 1399);
        assert!(app.seerr_sheet.submitting);
        requests.try_iter().for_each(drop);
        app.submit_seerr_request(&mut tx);
        assert!(
            !requests
                .try_iter()
                .any(|r| matches!(r, DaemonReq::SeerrSubmitRequest { .. }))
        );

        // A completion for an older attempt cannot release the live reservation.
        responses
            .send(DaemonResp::SeerrRequestSubmitted {
                media_type: "tv".into(),
                tmdb_id: 1399,
                attempt: attempt + 9,
                result: Ok(SeerrRequestSummary::default()),
            })
            .unwrap();
        app.poll(&mut tx);
        assert!(app.discover.pending_requests.contains(&("tv".into(), 1399)));

        responses
            .send(DaemonResp::SeerrRequestSubmitted {
                media_type: "tv".into(),
                tmdb_id: 1399,
                attempt,
                result: Ok(SeerrRequestSummary {
                    id: 12,
                    request_status: 1,
                    ..Default::default()
                }),
            })
            .unwrap();
        app.poll(&mut tx);
        assert!(!app.discover.pending_requests.contains(&("tv".into(), 1399)));
        assert!(!app.seerr_sheet.submitting);
        assert!(
            matches!(app.dialog, Some(Dialog::SeerrRequest { tmdb_id: 1399, .. })),
            "an older completion must not dismiss a reopened sheet"
        );
        assert_eq!(app.toasts.len(), 1, "one accepted toast");
    }

    #[test]
    fn stale_seerr_replies_never_replace_newer_state() {
        let (mut app, _requests, responses) = connected();
        let mut tx = Tx::default();
        app.route = Route::Discover;

        app.discover.discover_gen = 0;
        app.load_seerr_discover(false);
        let old_discover = app.discover.discover_gen;
        app.load_seerr_discover(true);
        let new_discover = app.discover.discover_gen;
        let payload = |title: &str| SeerrDiscoverPayload {
            trending: vec![seerr_sr(1, "movie", title)],
            ..Default::default()
        };
        responses
            .send(DaemonResp::SeerrDiscover {
                r#gen: old_discover,
                result: Ok(payload("old")),
            })
            .unwrap();
        app.poll(&mut tx);
        assert!(app.discover.payload.is_none());
        responses
            .send(DaemonResp::SeerrDiscover {
                r#gen: new_discover,
                result: Ok(payload("new")),
            })
            .unwrap();
        app.poll(&mut tx);
        assert_eq!(
            app.discover.payload.as_ref().unwrap().trending[0].title,
            "new"
        );

        app.open_discover_search("a");
        let old_search = app.discover.search_gen;
        app.open_discover_search("b");
        let new_search = app.discover.search_gen;
        responses
            .send(DaemonResp::SeerrLocal {
                r#gen: old_search,
                local: vec![MediaItem {
                    id: "old".into(),
                    name: "Old".into(),
                    item_type: "Movie".into(),
                    ..Default::default()
                }],
            })
            .unwrap();
        responses
            .send(DaemonResp::SeerrSearch {
                r#gen: old_search,
                result: Ok(vec![seerr_sr(1, "movie", "old")]),
            })
            .unwrap();
        app.poll(&mut tx);
        assert!(app.discover.search_local.is_empty());
        assert!(app.discover.search_results.is_empty());
        responses
            .send(DaemonResp::SeerrLocal {
                r#gen: new_search,
                local: vec![MediaItem {
                    id: "new".into(),
                    name: "New".into(),
                    item_type: "Movie".into(),
                    ..Default::default()
                }],
            })
            .unwrap();
        responses
            .send(DaemonResp::SeerrSearch {
                r#gen: new_search,
                result: Ok(vec![seerr_sr(2, "movie", "new")]),
            })
            .unwrap();
        app.poll(&mut tx);
        assert_eq!(app.discover.search_local[0].id, "new");
        assert_eq!(app.discover.search_results[0].title, "new");

        app.discover.peek_open = true;
        app.discover.peek_subject = Some(("movie".into(), 5));
        app.fetch_discover_peek_detail();
        let old_detail = app.discover.detail_gen;
        app.fetch_discover_peek_detail();
        let new_detail = app.discover.detail_gen;
        let detail = |title: &str| SeerrDetail {
            id: 5,
            media_type: "movie".into(),
            title: title.into(),
            media_status: Some(1),
            ..Default::default()
        };
        responses
            .send(DaemonResp::SeerrDetail {
                media_type: "movie".into(),
                tmdb_id: 5,
                r#gen: old_detail,
                result: Ok(Box::new((detail("old"), Vec::new(), None))),
            })
            .unwrap();
        app.poll(&mut tx);
        assert!(app.discover.peek_detail.is_none());
        responses
            .send(DaemonResp::SeerrDetail {
                media_type: "movie".into(),
                tmdb_id: 5,
                r#gen: new_detail,
                result: Ok(Box::new((detail("new"), Vec::new(), None))),
            })
            .unwrap();
        app.poll(&mut tx);
        assert_eq!(app.discover.peek_detail.as_ref().unwrap().title, "new");

        app.open_seerr_request_sheet("movie", 10);
        let old_sheet = app.seerr_sheet.detail_gen;
        app.open_seerr_request_sheet("movie", 20);
        let new_sheet = app.seerr_sheet.detail_gen;
        let sheet_detail = |id: i64| SeerrDetail {
            id,
            media_type: "movie".into(),
            title: format!("Film {id}"),
            media_status: Some(1),
            ..Default::default()
        };
        responses
            .send(DaemonResp::SeerrDetail {
                media_type: "movie".into(),
                tmdb_id: 10,
                r#gen: old_sheet,
                result: Ok(Box::new((
                    sheet_detail(10),
                    vec![seerr_profile_default()],
                    None,
                ))),
            })
            .unwrap();
        app.poll(&mut tx);
        assert!(app.seerr_sheet.detail.is_none());
        responses
            .send(DaemonResp::SeerrDetail {
                media_type: "movie".into(),
                tmdb_id: 20,
                r#gen: new_sheet,
                result: Ok(Box::new((
                    sheet_detail(20),
                    vec![seerr_profile_default()],
                    None,
                ))),
            })
            .unwrap();
        app.poll(&mut tx);
        assert_eq!(app.seerr_sheet.detail.as_ref().unwrap().id, 20);

        app.load_seerr_requests();
        let old_requests = app.discover.requests_gen;
        app.load_seerr_requests();
        let new_requests = app.discover.requests_gen;
        let row = |id: i64| SeerrRequestItem {
            id,
            media_type: "movie".into(),
            tmdb_id: id,
            title: format!("Row {id}"),
            ..Default::default()
        };
        responses
            .send(DaemonResp::SeerrRequests {
                r#gen: old_requests,
                result: Ok(vec![row(1)]),
            })
            .unwrap();
        app.poll(&mut tx);
        assert!(app.discover.requests.is_empty());
        responses
            .send(DaemonResp::SeerrRequests {
                r#gen: new_requests,
                result: Ok(vec![row(2)]),
            })
            .unwrap();
        app.poll(&mut tx);
        assert_eq!(app.discover.requests[0].id, 2);
    }

    #[test]
    fn sync_updated_refreshes_active_library_detail_and_discover_without_reload() {
        let (mut app, requests, responses) = connected();
        let mut tx = Tx::default();

        app.route = Route::Library("movies".into());
        app.peek_item_id = Some("m-1".into());
        responses
            .send(DaemonResp::RemoteCommand(serde_json::json!({
                "cmd": "refresh_home"
            })))
            .unwrap();
        app.poll(&mut tx);
        let got: Vec<DaemonReq> = requests.try_iter().collect();
        assert!(got.iter().any(|r| matches!(r, DaemonReq::FetchHome)));
        assert!(got.iter().any(
            |r| matches!(r, DaemonReq::FetchLibrary { library_id, .. } if library_id == "movies")
        ));
        assert!(
            got.iter()
                .any(|r| matches!(r, DaemonReq::FetchDetail(id) if id == "m-1"))
        );

        app.route = Route::Detail("show-9".into());
        responses
            .send(DaemonResp::RemoteCommand(serde_json::json!({
                "cmd": "refresh_home"
            })))
            .unwrap();
        app.poll(&mut tx);
        let got: Vec<DaemonReq> = requests.try_iter().collect();
        assert!(
            got.iter()
                .any(|r| matches!(r, DaemonReq::FetchDetail(id) if id == "show-9"))
        );

        app.route = Route::Discover;
        responses
            .send(DaemonResp::RemoteCommand(serde_json::json!({
                "cmd": "refresh_home"
            })))
            .unwrap();
        app.poll(&mut tx);
        let got: Vec<DaemonReq> = requests.try_iter().collect();
        assert!(
            got.iter()
                .any(|r| matches!(r, DaemonReq::FetchSeerrDiscover { refresh: false, .. }))
        );
        assert!(
            got.iter()
                .any(|r| matches!(r, DaemonReq::FetchSeerrRequests { .. }))
        );
    }

    #[test]
    fn desired_surface_px_scales_to_even_physical_bounds() {
        assert_eq!(App::desired_surface_px(1280.0, 800.0, 2.0), [2560, 1600]);
        assert_eq!(App::desired_surface_px(1441.0, 901.0, 1.0), [1440, 900]);
        assert_eq!(App::desired_surface_px(2560.0, 1600.0, 2.0), [3840, 2160]);
        assert_eq!(App::desired_surface_px(320.0, 200.0, 1.0), [640, 360]);
    }

    #[test]
    fn clip_export_burns_active_subtitles_when_running_and_omits_when_off() {
        let (mut app, requests, _responses) = connected();
        let mut tx = Tx::default();
        app.active_item = Some(MediaItem {
            id: "ep-1".into(),
            name: "Episode 1".into(),
            ..Default::default()
        });
        app.playback.clip_mark_in = Some(10.0);
        app.playback.clip_mark_out = Some(15.0);
        app.playback.active_audio_jf_index = Some(4);
        app.playback.active_sub_jf_index = Some(2);
        app.playback.sub_delay_secs = -0.2;

        app.trigger_clip_export(true, &mut tx);
        let req = requests
            .try_iter()
            .find_map(|r| match r {
                DaemonReq::ExportClip(c) => Some(c),
                _ => None,
            })
            .expect("clip export request sent");
        assert!(req.burn_subs);
        assert_eq!(req.subtitle_index, Some(2));
        assert_eq!(req.audio_index, Some(4));
        assert_eq!(req.sub_delay_secs, Some(-0.2));

        app.playback.active_sub_jf_index = None;
        app.playback.subtitle_index = None;
        app.trigger_clip_export(false, &mut tx);
        let req = requests
            .try_iter()
            .find_map(|r| match r {
                DaemonReq::ExportClip(c) => Some(c),
                _ => None,
            })
            .expect("second clip export request sent");
        assert!(!req.burn_subs);
        assert_eq!(req.subtitle_index, None);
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

    fn item(id: &str) -> MediaItem {
        MediaItem {
            id: id.into(),
            name: id.into(),
            item_type: "Movie".into(),
            ..Default::default()
        }
    }

    fn ready_response(item: MediaItem, play_gen: u64) -> DaemonResp {
        let decision = TrackDecision {
            item_id: item.id.clone(),
            series_id: None,
            audio_index: None,
            subtitle_index: None,
            secondary_subtitle_index: None,
            reason: "heuristic".into(),
            source: "heuristic".into(),
            confidence: 1.0,
            stream_signature: String::new(),
        };
        DaemonResp::ReadyToPlay {
            item,
            decision,
            segments: Vec::new(),
            start_secs: 0.0,
            sub_delay_secs: 0.0,
            speed: 1.0,
            stream_url: String::new(),
            external_subtitles: Vec::new(),
            next_episode: None,
            play_gen,
        }
    }

    fn preview_image(w: u32, pixel: [u8; 4]) -> Image {
        let cache = ImageCache::new(Arc::new(|| {}));
        let pixels: Vec<u8> = pixel
            .iter()
            .copied()
            .cycle()
            .take((w * w * 4) as usize)
            .collect();
        cache.rgba(w, w, pixels)
    }

    #[test]
    fn remote_shader_and_tone_map_use_core_serde_names() {
        let (mut app, _requests, responses) = connected();
        let mut tx = Tx::default();
        for (wire, preset) in [
            ("reference", ShaderPreset::Reference),
            ("anime4k_a", ShaderPreset::Anime4kA),
            ("anime4k_b", ShaderPreset::Anime4kB),
            ("anime4k_c", ShaderPreset::Anime4kC),
        ] {
            responses
                .send(DaemonResp::RemoteCommand(serde_json::json!({
                    "cmd": "shader",
                    "preset": wire,
                })))
                .unwrap();
            app.poll(&mut tx);
            assert_eq!(app.playback.shader_preset, preset, "{wire}");
        }
        responses
            .send(DaemonResp::RemoteCommand(serde_json::json!({
                "cmd": "shader",
                "preset": "anime4k-c",
            })))
            .unwrap();
        app.poll(&mut tx);
        assert_eq!(app.playback.shader_preset, ShaderPreset::Anime4kC);

        for (wire, mode) in [
            ("auto", ToneMapping::Auto),
            ("bt2446a", ToneMapping::Bt2446a),
            ("spline", ToneMapping::Spline),
            ("reinhard", ToneMapping::Reinhard),
            ("clip", ToneMapping::Clip),
        ] {
            responses
                .send(DaemonResp::RemoteCommand(serde_json::json!({
                    "cmd": "tone_map",
                    "mode": wire,
                })))
                .unwrap();
            app.poll(&mut tx);
            assert_eq!(app.playback.hdr_tone_mapping, mode, "{wire}");
        }
        responses
            .send(DaemonResp::RemoteCommand(serde_json::json!({
                "cmd": "tone_map",
                "mode": "bt.2446a",
            })))
            .unwrap();
        app.poll(&mut tx);
        assert_eq!(app.playback.hdr_tone_mapping, ToneMapping::Clip);
    }

    #[test]
    fn auto_anime4k_selects_anime_and_applies_configured_hdr() {
        let (mut app, _requests, responses) = connected();
        let mut tx = Tx::default();
        app.config.playback.auto_anime4k = true;
        app.config.playback.shader_preset = ShaderPreset::Anime4kB;
        app.config.playback.hdr_tone_mapping = ToneMapping::Bt2446a;

        let mut anime = item("anime");
        anime.genres = vec!["Animation".into(), "Drama".into()];
        responses
            .send(ready_response(anime.clone(), app.play_gen))
            .unwrap();
        app.poll(&mut tx);
        assert_eq!(app.playback.shader_preset, ShaderPreset::Anime4kA);
        assert_eq!(app.playback.hdr_tone_mapping, ToneMapping::Bt2446a);

        let mut japanese = item("japanese");
        japanese.streams.push(runefin_core::models::MediaStream {
            stream_type: "Audio".into(),
            language: Some("jpn".into()),
            ..Default::default()
        });
        responses
            .send(ready_response(japanese, app.play_gen))
            .unwrap();
        app.poll(&mut tx);
        assert_eq!(app.playback.shader_preset, ShaderPreset::Anime4kA);

        responses
            .send(ready_response(item("live-action"), app.play_gen))
            .unwrap();
        app.poll(&mut tx);
        assert_eq!(app.playback.shader_preset, ShaderPreset::Anime4kB);

        app.config.playback.auto_anime4k = false;
        responses.send(ready_response(anime, app.play_gen)).unwrap();
        app.poll(&mut tx);
        assert_eq!(app.playback.shader_preset, ShaderPreset::Anime4kB);
        assert_eq!(app.playback.hdr_tone_mapping, ToneMapping::Bt2446a);
    }

    #[test]
    fn chapter_markers_follow_config_until_a_live_toggle_and_reset_on_play() {
        let (mut app, _requests, responses) = connected();
        let mut tx = Tx::default();
        app.config.playback.show_chapter_markers = false;
        app.poll(&mut tx);
        assert!(!app.show_chapter_markers);

        app.toggle_chapter_markers();
        assert!(app.show_chapter_markers);
        app.poll(&mut tx);
        assert!(app.show_chapter_markers, "live override beats config");

        app.toggle_chapter_markers();
        app.config.playback.show_chapter_markers = true;
        app.poll(&mut tx);
        assert!(
            !app.show_chapter_markers,
            "override survives a config change"
        );

        responses
            .send(ready_response(item("film"), app.play_gen))
            .unwrap();
        app.poll(&mut tx);
        assert!(
            app.show_chapter_markers,
            "a new playback resets the override"
        );
        app.config.playback.show_chapter_markers = false;
        app.poll(&mut tx);
        assert!(!app.show_chapter_markers);
    }

    #[test]
    fn preview_buckets_are_bounded_deduped_and_clear_on_stop() {
        let (mut app, requests, responses) = connected();
        let mut tx = Tx::default();
        app.active_item = Some(item("ep"));
        app.playback.duration_secs = 1200.0;
        assert_eq!(app.preview_bucket_secs(42.5), 40);
        assert_eq!(app.preview_bucket_secs(44.99), 40);
        assert_eq!(app.preview_bucket_secs(45.0), 45);
        assert_eq!(app.preview_bucket_secs(-3.0), 0);
        assert_eq!(app.preview_bucket_secs(f64::NAN), 0);
        app.playback.duration_secs = 2400.0;
        assert_eq!(app.preview_bucket_secs(47.0), 40);
        assert_eq!(app.preview_bucket_secs(49.9), 40);
        assert_eq!(app.preview_bucket_secs(50.0), 50);
        app.playback.duration_secs = 1200.0;

        app.request_preview(42.5);
        assert!(matches!(
            requests.try_recv(),
            Ok(DaemonReq::FetchPreview { ref item_id, bucket_secs: 40 }) if item_id == "ep"
        ));
        app.request_preview(43.0);
        assert!(requests.try_recv().is_err(), "same bucket is in flight");
        assert_eq!(app.preview_inflight.len(), 1);
        assert!(app.get_preview(42.0).is_none());

        responses
            .send(DaemonResp::PreviewLoaded {
                item_id: "ep".into(),
                bucket_secs: 40,
                image: preview_image(2, [255, 0, 0, 255]),
            })
            .unwrap();
        app.poll(&mut tx);
        assert!(app.preview_inflight.is_empty());
        assert!(app.preview_thumbs.contains_key(&("ep".into(), 40)));
        assert!(app.get_preview(42.0).is_some());
        assert!(app.get_preview(55.0).is_some(), "15s is still near");
        assert!(app.get_preview(55.1).is_none());
        app.preview_thumbs
            .insert(("ep".into(), 45), preview_image(3, [0, 255, 0, 255]));
        assert_eq!(
            app.get_preview(44.9).unwrap().wait().unwrap(),
            [2, 2],
            "the exact bucket beats a closer frame from a later bucket"
        );
        assert_eq!(app.get_preview(46.0).unwrap().wait().unwrap(), [3, 3]);
        app.request_preview(42.0);
        assert!(
            requests.try_recv().is_err(),
            "cached frame is not refetched"
        );

        app.request_preview(60.0);
        assert!(matches!(
            requests.try_recv(),
            Ok(DaemonReq::FetchPreview { ref item_id, bucket_secs: 60 }) if item_id == "ep"
        ));
        responses
            .send(DaemonResp::PreviewFailed {
                item_id: "ep".into(),
                bucket_secs: 60,
            })
            .unwrap();
        app.poll(&mut tx);
        assert!(app.preview_failed.contains(&("ep".into(), 60)));
        app.request_preview(60.5);
        assert!(requests.try_recv().is_err(), "failures are remembered");

        app.stop_playback_only();
        assert!(app.preview_thumbs.is_empty());
        assert!(app.preview_inflight.is_empty());
        assert!(app.preview_failed.is_empty());
        // A late reply for the stopped item is dropped.
        responses
            .send(DaemonResp::PreviewLoaded {
                item_id: "ep".into(),
                bucket_secs: 80,
                image: preview_image(2, [0, 255, 0, 255]),
            })
            .unwrap();
        app.poll(&mut tx);
        assert!(app.preview_thumbs.is_empty());

        // Requests are capped at 64 keys.
        app.active_item = Some(item("ep"));
        app.playback.item_id = Some("ep".into());
        for i in 0..70 {
            app.request_preview(i as f64 * 5.0);
        }
        assert_eq!(app.preview_inflight.len(), PREVIEW_CAP);
        let sent = requests
            .try_iter()
            .filter(|r| matches!(r, DaemonReq::FetchPreview { .. }))
            .count();
        assert_eq!(sent, PREVIEW_CAP, "bounded network work while scrubbing");
        app.stop_playback_only();
        assert!(app.preview_inflight.is_empty());
    }

    #[test]
    fn favorites_update_every_surface_optimistically() {
        let (mut app, requests, _responses) = connected();
        let mut tx = Tx::default();
        let film = || MediaItem {
            id: "m1".into(),
            name: "Film".into(),
            item_type: "Movie".into(),
            is_favorite: false,
            ..Default::default()
        };
        let mut other = item("other");
        other.is_favorite = true;
        app.home = Some(HomePayload {
            hero: Some(film()),
            continue_watching: vec![film()],
            next_up: vec![film()],
            recently_added: vec![film()],
            from_requests: vec![film()],
            favorites: vec![film()],
            ..Default::default()
        });
        app.library_items
            .insert("movies".into(), vec![film(), other.clone()]);
        app.library_items.insert("tv".into(), vec![film()]);
        let page = || ItemDetailPayload {
            item: film(),
            seasons: vec![film()],
            episodes: vec![film()],
            next_episode: Some(film()),
            track_decision: None,
            similar: vec![film()],
        };
        app.detail = Some(page());
        app.peek_detail = Some(page());
        app.person = Some(PersonPayload {
            name: "p".into(),
            items: vec![film(), other.clone()],
        });
        app.studio = Some(PersonPayload {
            name: "s".into(),
            items: vec![film(), other.clone()],
        });
        app.active_item = Some(film());
        app.discover.search_local.push(film());

        app.toggle_favorite("m1".into(), false, &mut tx);
        assert!(
            app.home
                .as_ref()
                .unwrap()
                .hero
                .as_ref()
                .unwrap()
                .is_favorite
        );
        assert!(app.home.as_ref().unwrap().continue_watching[0].is_favorite);
        assert!(app.home.as_ref().unwrap().next_up[0].is_favorite);
        assert!(app.home.as_ref().unwrap().recently_added[0].is_favorite);
        assert!(app.home.as_ref().unwrap().from_requests[0].is_favorite);
        assert!(app.home.as_ref().unwrap().favorites[0].is_favorite);
        assert!(app.library_items["movies"][0].is_favorite);
        assert!(app.library_items["tv"][0].is_favorite);
        let detail = app.detail.as_ref().unwrap();
        assert!(detail.item.is_favorite);
        assert!(detail.seasons[0].is_favorite);
        assert!(detail.episodes[0].is_favorite);
        assert!(detail.next_episode.as_ref().unwrap().is_favorite);
        assert!(detail.similar[0].is_favorite);
        let peek = app.peek_detail.as_ref().unwrap();
        assert!(peek.item.is_favorite && peek.episodes[0].is_favorite);
        assert!(app.person.as_ref().unwrap().items[0].is_favorite);
        assert!(app.studio.as_ref().unwrap().items[0].is_favorite);
        assert!(app.active_item.as_ref().unwrap().is_favorite);
        assert!(app.discover.search_local[0].is_favorite);
        assert!(app.library_items["movies"][1].is_favorite);
        assert!(app.person.as_ref().unwrap().items[1].is_favorite);
        assert_eq!(app.toasts.len(), 1);
        assert!(matches!(
            requests.try_recv(),
            Ok(DaemonReq::SetFavorite { ref item_id, favorite: true }) if item_id == "m1"
        ));

        app.toggle_favorite("m1".into(), true, &mut tx);
        assert!(!app.library_items["movies"][0].is_favorite);
        assert!(!app.detail.as_ref().unwrap().item.is_favorite);
        assert!(!app.peek_detail.as_ref().unwrap().item.is_favorite);
        assert!(!app.person.as_ref().unwrap().items[0].is_favorite);
        assert!(!app.studio.as_ref().unwrap().items[0].is_favorite);
        assert_eq!(app.toasts.len(), 2);
        assert!(matches!(
            requests.try_recv(),
            Ok(DaemonReq::SetFavorite { ref item_id, favorite: false }) if item_id == "m1"
        ));
    }

    #[test]
    fn from_requests_shelf_is_between_next_up_and_queue() {
        let mut app = App::new();
        app.home = Some(HomePayload {
            hero: Some(item("hero")),
            continue_watching: vec![item("c")],
            next_up: vec![item("n")],
            recently_added: vec![item("r")],
            from_requests: vec![item("f1"), item("f2")],
            queue: vec![QueueEntry {
                id: 1,
                position: 0,
                item_id: "q".into(),
                title: "Q".into(),
                subtitle: String::new(),
                item_type: "Movie".into(),
                runtime_secs: 60.0,
                added_at: String::new(),
            }],
            ..Default::default()
        });
        let mut order = vec![app.home_shelf];
        for _ in 0..5 {
            assert!(app.move_selection(0, 1));
            order.push(app.home_shelf);
        }
        assert_eq!(order, [0, 1, 2, HOME_FROM_REQUESTS, HOME_QUEUE, 3]);
        for _ in 0..5 {
            assert!(app.move_selection(0, -1));
        }
        assert_eq!(app.home_shelf, 0);

        assert!(app.move_selection(0, 3));
        assert_eq!(app.selected_item_id().as_deref(), Some("f1"));
        assert_eq!(
            app.scroll_target_pending,
            Some(("shelf-scroll-from-requests".into(), 0.0, 0.0))
        );
        assert!(app.move_selection(1, 0));
        assert_eq!(app.selected_item_id().as_deref(), Some("f2"));
        let reveal = app
            .scroll_reveals
            .iter()
            .find(|r| r.viewport == "shelf-scroll-from-requests")
            .expect("from-requests card reveal");
        assert!(reveal.horizontal);
        assert_eq!(reveal.target, "from-requests-card-f2");
        assert_eq!((reveal.lead, reveal.trail), (28.0, 28.0));
        assert!(app.move_selection(-1, 0));
        assert_eq!(
            app.scroll_target_pending,
            Some(("shelf-scroll-from-requests".into(), 0.0, 0.0))
        );
        assert!(!app.scroll_reveals.iter().any(|r| r.horizontal));
    }

    #[test]
    fn arrival_toasts_selects_item_and_refreshes_home_only_on_home_updated() {
        let (mut app, requests, responses) = connected();
        let mut tx = Tx::default();
        app.route = Route::Library("movies".into());
        responses
            .send(DaemonResp::SeerrArrived {
                item_id: "local-604".into(),
                title: "The Matrix".into(),
                media_type: "movie".into(),
                year: Some(1999),
            })
            .unwrap();
        app.poll(&mut tx);
        assert_eq!(app.last_arrived_item_id.as_deref(), Some("local-604"));
        assert_eq!(app.toasts.len(), 1);
        let got: Vec<DaemonReq> = requests.try_iter().collect();
        assert!(got.iter().any(|r| matches!(r, DaemonReq::FetchHome)));
        assert!(got.iter().any(
            |r| matches!(r, DaemonReq::FetchLibrary { library_id, favorites: false, .. } if library_id == "movies")
        ));

        responses.send(DaemonResp::HomeUpdated).unwrap();
        app.poll(&mut tx);
        let got: Vec<DaemonReq> = requests.try_iter().collect();
        assert_eq!(got.len(), 1);
        assert!(matches!(got[0], DaemonReq::FetchHome));
    }
}
