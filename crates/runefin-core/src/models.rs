use serde::{Deserialize, Serialize};
use std::collections::HashMap;

pub const TICKS_PER_SEC: i64 = 10_000_000;

pub fn ticks_to_secs(ticks: i64) -> f64 {
    (ticks as f64) / (TICKS_PER_SEC as f64)
}

pub fn secs_to_ticks(secs: f64) -> i64 {
    (secs.max(0.0) * (TICKS_PER_SEC as f64)).round() as i64
}

pub fn format_duration(secs: f64) -> String {
    let total = secs.max(0.0).round() as u64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

pub fn format_runtime_short(secs: f64) -> String {
    let mins = (secs.max(0.0) / 60.0).round() as u64;
    let h = mins / 60;
    let m = mins % 60;
    if h > 0 && m > 0 {
        format!("{h}h {m}m")
    } else if h > 0 {
        format!("{h}h")
    } else {
        format!("{m}m")
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LibraryView {
    pub id: String,
    pub name: String,
    /// `"movies"`, `"tvshows"`, `"youtube"` (detected for Pinchflat library), etc.
    pub collection_type: String,
    pub is_youtube: bool,
    pub item_count: i64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct MediaStream {
    pub index: i32,
    /// `"Video"`, `"Audio"`, `"Subtitle"`
    pub stream_type: String,
    pub codec: String,
    pub language: Option<String>,
    pub title: Option<String>,
    pub display_title: String,
    pub is_default: bool,
    pub is_forced: bool,
    pub is_external: bool,
    pub is_hearing_impaired: bool,
    pub channels: Option<i32>,
    pub bit_depth: Option<i32>,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub video_range: Option<String>,
    pub video_range_type: Option<String>,
    pub bit_rate: Option<i64>,
    pub delivery_url: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Chapter {
    pub start_secs: f64,
    pub name: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MediaSegment {
    pub id: String,
    /// `"Intro"`, `"Outro"`, `"Recap"`, `"Preview"`, `"Sponsor"`, `"SelfPromo"`, `"Interaction"`
    pub kind: String,
    pub start_secs: f64,
    pub end_secs: f64,
    /// `"jellyfin"`, `"chapter"`, `"sponsorblock"`
    pub source: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PersonCredit {
    pub id: String,
    pub name: String,
    pub role: Option<String>,
    /// `"Director"`, `"Actor"`, `"Writer"`, `"Composer"`, `"Producer"`
    pub kind: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct MediaItem {
    pub id: String,
    pub name: String,
    pub original_title: Option<String>,
    /// `"Movie"`, `"Series"`, `"Season"`, `"Episode"`, `"Video"`
    pub item_type: String,
    pub library_id: Option<String>,
    pub library_name: Option<String>,
    pub is_youtube: bool,
    pub series_id: Option<String>,
    pub series_name: Option<String>,
    pub season_id: Option<String>,
    pub season_number: Option<i32>,
    pub episode_number: Option<i32>,
    pub production_year: Option<i32>,
    pub premiere_date: Option<String>,
    pub date_created: Option<String>,
    pub overview: Option<String>,
    pub community_rating: Option<f32>,
    pub official_rating: Option<String>,
    pub runtime_secs: f64,
    pub position_secs: f64,
    pub played: bool,
    pub play_count: i32,
    pub is_favorite: bool,
    pub last_played_date: Option<String>,
    pub container: Option<String>,
    pub path: Option<String>,
    pub primary_image_tag: Option<String>,
    pub backdrop_image_tag: Option<String>,
    pub thumb_image_tag: Option<String>,
    pub series_primary_image_tag: Option<String>,
    pub genres: Vec<String>,
    pub studios: Vec<String>,
    pub tags: Vec<String>,
    pub provider_ids: HashMap<String, String>,
    pub people: Vec<PersonCredit>,
    pub streams: Vec<MediaStream>,
    pub chapters: Vec<Chapter>,
    pub segments: Vec<MediaSegment>,
    pub child_count: Option<i32>,
    pub unwatched_count: Option<i32>,
    pub offline_path: Option<String>,
    pub offline_status: Option<String>,
}

impl MediaItem {
    pub fn progress_fraction(&self) -> f32 {
        if self.runtime_secs <= 1.0 || self.position_secs <= 0.0 {
            return 0.0;
        }
        (self.position_secs / self.runtime_secs).clamp(0.0, 1.0) as f32
    }

    pub fn remaining_secs(&self) -> f64 {
        (self.runtime_secs - self.position_secs).max(0.0)
    }

    pub fn episode_code(&self) -> Option<String> {
        match (self.season_number, self.episode_number) {
            (Some(s), Some(e)) => Some(format!("S{s:02}E{e:02}")),
            (None, Some(e)) => Some(format!("E{e:02}")),
            _ => None,
        }
    }

    pub fn video_badge(&self) -> Option<String> {
        let v = self.streams.iter().find(|s| s.stream_type == "Video")?;
        let mut parts = Vec::new();
        if let Some(h) = v.height {
            if h >= 2000 {
                parts.push("4K".to_string());
            } else if h >= 1000 {
                parts.push("1080p".to_string());
            } else if h >= 700 {
                parts.push("720p".to_string());
            } else {
                parts.push(format!("{h}p"));
            }
        }
        let codec = v.codec.to_uppercase();
        if !codec.is_empty() {
            parts.push(codec);
        }
        if v.bit_depth == Some(10) {
            parts.push("10-bit".into());
        }
        if let Some(ref vrt) = v.video_range_type {
            let upper = vrt.to_uppercase();
            if upper != "SDR" && !upper.is_empty() {
                if upper.contains("DOVI") {
                    parts.push("DV".into());
                } else {
                    parts.push(upper);
                }
            }
        }
        Some(parts.join(" · "))
    }

    pub fn poster_item_id(&self) -> &str {
        if self.primary_image_tag.is_some() {
            &self.id
        } else if let Some(ref sid) = self.series_id {
            sid
        } else {
            &self.id
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TrackDecision {
    pub item_id: String,
    pub series_id: Option<String>,
    pub audio_index: Option<i32>,
    pub subtitle_index: Option<i32>,
    pub secondary_subtitle_index: Option<i32>,
    pub reason: String,
    /// `"user_override"`, `"decider"`, `"heuristic"`
    pub source: String,
    pub confidence: f64,
    pub stream_signature: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PlaybackSnapshot {
    pub active: bool,
    pub item_id: Option<String>,
    pub title: String,
    pub subtitle_line: String,
    pub series_id: Option<String>,
    pub position_secs: f64,
    pub duration_secs: f64,
    pub paused: bool,
    pub buffering: bool,
    pub cache_ahead_secs: f64,
    pub speed: f64,
    pub volume: f64,
    pub muted: bool,
    pub audio_index: Option<i32>,
    pub subtitle_index: Option<i32>,
    pub secondary_subtitle_index: Option<i32>,
    pub sub_delay_secs: f64,
    pub active_sub_text: String,
    pub audio_device: String,
    pub hwdec: String,
    pub backend: String,
    pub gpu_pass_us: u64,
    pub pip_mode: bool,
    pub clip_mark_in: Option<f64>,
    pub clip_mark_out: Option<f64>,
    pub syncplay_group_id: Option<String>,
    pub updated_at_ms: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct QueueEntry {
    pub id: i64,
    pub position: i64,
    pub item_id: String,
    pub title: String,
    pub subtitle: String,
    pub item_type: String,
    pub runtime_secs: f64,
    pub added_at: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DownloadJob {
    pub item_id: String,
    pub title: String,
    pub subtitle: String,
    /// `"queued"`, `"downloading"`, `"completed"`, `"failed"`, `"paused"`
    pub status: String,
    pub bytes_downloaded: u64,
    pub total_bytes: u64,
    pub local_path: Option<String>,
    pub error: Option<String>,
    pub updated_at: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AudioDeviceInfo {
    pub name: String,
    pub description: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HomePayload {
    pub hero: Option<MediaItem>,
    pub continue_watching: Vec<MediaItem>,
    pub next_up: Vec<MediaItem>,
    pub recently_added: Vec<MediaItem>,
    pub queue: Vec<QueueEntry>,
    pub libraries: Vec<LibraryView>,
    pub last_sync_epoch_ms: i64,
    pub offline_mode: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ItemDetailPayload {
    pub item: MediaItem,
    pub seasons: Vec<MediaItem>,
    pub episodes: Vec<MediaItem>,
    pub next_episode: Option<MediaItem>,
    pub track_decision: Option<TrackDecision>,
    pub similar: Vec<MediaItem>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PersonPayload {
    pub name: String,
    pub items: Vec<MediaItem>,
}

// ---- Jellyfin Remote Sessions & SyncPlay ----

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RemoteSession {
    pub id: String,
    pub user_id: Option<String>,
    pub user_name: String,
    pub client: String,
    pub device_name: String,
    pub device_id: String,
    pub now_playing_id: Option<String>,
    pub now_playing_name: Option<String>,
    pub now_playing_series: Option<String>,
    pub position_secs: f64,
    pub runtime_secs: f64,
    pub is_paused: bool,
    pub play_method: String,
    pub is_transcoding: bool,
    pub transcode_reasons: Vec<String>,
    pub transcode_video_codec: Option<String>,
    pub transcode_audio_codec: Option<String>,
    pub transcode_fps: Option<f32>,
    pub supports_remote_control: bool,
    pub last_activity: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SyncPlayGroup {
    pub group_id: String,
    pub group_name: String,
    pub state: String,
    pub participants: Vec<String>,
    pub last_updated_at: String,
}

// ---- Admin Models ----

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ServerInfo {
    pub id: String,
    pub server_name: String,
    pub version: String,
    pub operating_system: String,
    pub local_address: String,
    pub has_pending_restart: bool,
    pub can_self_restart: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ScheduledTask {
    pub id: String,
    pub name: String,
    pub category: String,
    pub description: String,
    pub state: String,
    pub current_progress_percentage: Option<f64>,
    pub last_execution_status: Option<String>,
    pub last_execution_end: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct JellyfinUser {
    pub id: String,
    pub name: String,
    pub is_admin: bool,
    pub is_disabled: bool,
    pub is_hidden: bool,
    pub enable_video_transcoding: bool,
    pub enable_audio_transcoding: bool,
    pub enable_remote_access: bool,
    pub enable_content_downloading: bool,
    pub last_activity_date: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ApiKeyInfo {
    pub access_token: String,
    pub app_name: String,
    pub date_created: String,
    pub is_active: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PluginInfo {
    pub id: String,
    pub name: String,
    pub version: String,
    pub status: String,
    pub description: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ServerLogFile {
    pub name: String,
    pub date_created: String,
    pub date_modified: String,
    pub size: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VirtualFolder {
    pub name: String,
    pub collection_type: Option<String>,
    pub item_id: String,
    pub locations: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RemoteSearchResult {
    pub name: String,
    pub production_year: Option<i32>,
    pub overview: Option<String>,
    pub image_url: Option<String>,
    pub search_provider_name: String,
    pub provider_ids: HashMap<String, String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AdminOverview {
    pub server: ServerInfo,
    pub sessions: Vec<RemoteSession>,
    pub transcoding_count: usize,
    pub libraries: Vec<VirtualFolder>,
    pub users: Vec<JellyfinUser>,
    pub tasks: Vec<ScheduledTask>,
    pub plugins: Vec<PluginInfo>,
    pub api_keys: Vec<ApiKeyInfo>,
    pub logs: Vec<ServerLogFile>,
}

// ---- Ecosystem Models ----

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SeerrSearchResult {
    pub id: i64,
    pub media_type: String,
    pub title: String,
    pub year: Option<String>,
    pub overview: Option<String>,
    pub poster_path: Option<String>,
    pub status: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ClipExportRequest {
    pub item_id: String,
    pub start_secs: f64,
    pub end_secs: f64,
    pub burn_subs: bool,
    pub subtitle_index: Option<i32>,
    pub upload_zipline: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ClipExportResult {
    pub local_path: String,
    pub zipline_url: Option<String>,
    pub duration_secs: f64,
    pub bytes: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DaemonEvent {
    pub kind: String,
    pub payload: serde_json::Value,
    pub ts_ms: i64,
}
