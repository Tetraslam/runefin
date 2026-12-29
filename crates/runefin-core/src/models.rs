use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;

use crate::config::{ShaderPreset, ToneMapping};

pub use crate::episodes::{inferred_episode_number, sort_episodes};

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
    #[serde(default)]
    pub is_original: bool,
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
    /// Legacy databases may contain credential-bearing upstream URLs.
    #[serde(skip)]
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
    /// `"jellyfin"`, `"chapter"`, `"chapter-heuristic"`, `"sponsorblock"`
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

/// Jellyfin trickplay tile-sheet metadata.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrickplayInfo {
    pub width: u32,
    pub height: u32,
    pub tile_width: u32,
    pub tile_height: u32,
    pub thumbnail_count: u32,
    pub interval_ms: u32,
    pub media_source_id: String,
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
    /// Jellyfin stream index of the media source's default audio track.
    #[serde(default)]
    pub default_audio_index: Option<i32>,
    /// Jellyfin stream index of the media source's default subtitle track.
    #[serde(default)]
    pub default_subtitle_index: Option<i32>,
    #[serde(default)]
    pub original_language: Option<String>,
    #[serde(default)]
    pub media_source_id: Option<String>,
    #[serde(default)]
    pub trickplay: Option<TrickplayInfo>,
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
        if let Some((s, e)) = crate::episodes::display_season_episode(self) {
            return Some(format!("S{s:02}E{e:02}"));
        }
        match (self.season_number, self.episode_number) {
            (Some(s), Some(e)) => Some(format!("S{s:02}E{e:02}")),
            (None, Some(e)) => Some(format!("E{e:02}")),
            _ => None,
        }
    }

    pub fn video_badge(&self) -> Option<String> {
        let v = self.streams.iter().find(|s| s.stream_type == "Video")?;
        let mut parts = Vec::new();
        // Either side qualifies: cropped masters lose height, 4:3 ones lose width.
        let at_least = |w, h| v.width.is_some_and(|x| x >= w) || v.height.is_some_and(|x| x >= h);
        if at_least(3800, 2000) {
            parts.push("4K".to_string());
        } else if at_least(1800, 1000) {
            parts.push("1080p".to_string());
        } else if at_least(1200, 680) {
            parts.push("720p".to_string());
        } else if let Some(h) = v.height {
            parts.push(format!("{h}p"));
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

/// A track observed in mpv's `track-list`. `id` is only unique per `kind`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MpvTrack {
    pub id: i32,
    /// `"video"`, `"audio"`, `"sub"`
    #[serde(alias = "type")]
    pub kind: String,
    pub lang: Option<String>,
    pub title: Option<String>,
    pub codec: Option<String>,
    pub external: bool,
    /// Local binding evidence only. Never publish upstream paths in snapshots.
    #[serde(alias = "external-filename", skip_serializing)]
    pub external_filename: Option<String>,
    pub selected: bool,
    #[serde(alias = "default")]
    pub is_default: bool,
    #[serde(alias = "forced")]
    pub is_forced: bool,
    #[serde(alias = "ff-index")]
    pub ff_index: Option<i32>,
    #[serde(alias = "demux-channel-count")]
    pub channels: Option<i32>,
}

/// A Jellyfin sidecar subtitle to attach to mpv.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExternalSubtitle {
    pub jf_index: i32,
    /// Register only a local file or a credential-free daemon proxy URL.
    pub url: String,
    pub title: String,
    pub language: Option<String>,
    pub codec: String,
    pub is_default: bool,
    pub is_forced: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlaybackStats {
    pub video_codec: String,
    pub video_dims: String,
    pub fps: f64,
    pub bitrate_kbps: u64,
    pub dropped_frames: i64,
    pub hwdec: String,
    pub dmabuf_format: String,
    pub gpu_pass_us: u64,
    pub cache_mib: f64,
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
    /// Incremented per load, so state from a previous file can be rejected.
    #[serde(default)]
    pub load_gen: u64,
    #[serde(default)]
    pub tracks: Vec<MpvTrack>,
    #[serde(default)]
    pub stats: PlaybackStats,
    #[serde(default)]
    pub eof_reached: bool,
    /// Jellyfin stream index of the active audio track, if it could be resolved.
    #[serde(default)]
    pub active_audio_jf_index: Option<i32>,
    /// Jellyfin stream index of the active subtitle track, if it could be resolved.
    #[serde(default)]
    pub active_sub_jf_index: Option<i32>,
    #[serde(default)]
    pub shader_preset: ShaderPreset,
    #[serde(default)]
    pub hdr_tone_mapping: ToneMapping,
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

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct HomePayload {
    pub hero: Option<MediaItem>,
    pub continue_watching: Vec<MediaItem>,
    pub next_up: Vec<MediaItem>,
    pub recently_added: Vec<MediaItem>,
    pub queue: Vec<QueueEntry>,
    pub libraries: Vec<LibraryView>,
    pub last_sync_epoch_ms: i64,
    pub offline_mode: bool,
    #[serde(default)]
    pub from_requests: Vec<MediaItem>,
    #[serde(default)]
    pub favorites: Vec<MediaItem>,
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
    #[serde(default)]
    pub supported_commands: Option<Vec<String>>,
    #[serde(default)]
    pub volume_level: Option<u8>,
    #[serde(default)]
    pub is_muted: Option<bool>,
    #[serde(default)]
    pub audio_stream_index: Option<i32>,
    #[serde(default)]
    pub subtitle_stream_index: Option<i32>,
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

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SeerrSearchResult {
    pub id: i64,
    pub media_type: String,
    pub title: String,
    pub year: Option<String>,
    pub overview: Option<String>,
    pub poster_path: Option<String>,
    pub status: Option<String>,
    pub backdrop_path: Option<String>,
    pub vote_average: Option<f64>,
    pub jellyfin_media_id: Option<String>,
    pub media_status_code: Option<i32>,
    pub request_status_code: Option<i32>,
    pub is_in_library: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SeerrAuthSource {
    Config,
    Env,
    Opa,
    JellyfinEnhanced,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SeerrStatus {
    pub configured: bool,
    pub active: bool,
    pub version: Option<String>,
    pub source: Option<SeerrAuthSource>,
    pub seerr_user_id: Option<i64>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SeerrDiscoverPayload {
    pub status: SeerrStatus,
    pub trending: Vec<SeerrSearchResult>,
    pub movies: Vec<SeerrSearchResult>,
    pub tv: Vec<SeerrSearchResult>,
    pub upcoming_movies: Vec<SeerrSearchResult>,
    pub upcoming_tv: Vec<SeerrSearchResult>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SeerrDetail {
    pub id: i64,
    pub media_type: String,
    pub title: String,
    pub tagline: Option<String>,
    pub year: Option<String>,
    pub overview: Option<String>,
    pub runtime_mins: Option<i32>,
    pub vote_average: Option<f64>,
    pub status_text: Option<String>,
    pub media_status: Option<i32>,
    pub jellyfin_media_id: Option<String>,
    pub poster_path: Option<String>,
    pub backdrop_path: Option<String>,
    pub genres: Vec<String>,
    pub cast: Vec<String>,
    pub directors: Vec<String>,
    pub seasons: Vec<SeerrSeason>,
    pub requests: Vec<SeerrRequestSummary>,
    pub similar: Vec<SeerrSearchResult>,
    pub download_progress: Option<f64>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SeerrSeason {
    pub season_number: i32,
    pub name: String,
    pub episode_count: i32,
    pub air_date: Option<String>,
    pub media_status: Option<i32>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SeerrRequestSummary {
    pub id: i64,
    pub request_status: i32,
    pub requested_by: Option<String>,
    pub created_at: Option<String>,
    pub seasons: Vec<i32>,
    pub can_remove: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SeerrRequestItem {
    pub id: i64,
    pub media_type: String,
    pub tmdb_id: i64,
    pub title: String,
    pub year: Option<String>,
    pub poster_path: Option<String>,
    pub request_status: i32,
    pub media_status: Option<i32>,
    pub requested_by: Option<String>,
    pub requested_by_id: Option<i64>,
    pub created_at: Option<String>,
    pub seasons: Vec<i32>,
    pub jellyfin_media_id: Option<String>,
    pub download_progress: Option<f64>,
    #[serde(default)]
    pub download_eta: Option<String>,
    pub can_remove: bool,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SeerrProfileOption {
    pub server_id: i32,
    pub profile_id: i32,
    pub name: String,
    #[serde(skip_serializing)]
    pub root_folder: Option<String>,
    pub is_default: bool,
    pub is_4k: bool,
}

impl fmt::Debug for SeerrProfileOption {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SeerrProfileOption")
            .field("server_id", &self.server_id)
            .field("profile_id", &self.profile_id)
            .field("name", &self.name)
            .field(
                "root_folder",
                &self.root_folder.as_ref().map(|_| "<hidden>"),
            )
            .field("is_default", &self.is_default)
            .field("is_4k", &self.is_4k)
            .finish()
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SeerrCreateRequest {
    pub media_type: String,
    pub tmdb_id: i64,
    pub seasons: Option<Vec<i32>>,
    pub server_id: Option<i32>,
    pub profile_id: Option<i32>,
    pub root_folder: Option<String>,
}

impl fmt::Debug for SeerrCreateRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SeerrCreateRequest")
            .field("media_type", &self.media_type)
            .field("tmdb_id", &self.tmdb_id)
            .field("seasons", &self.seasons)
            .field("server_id", &self.server_id)
            .field("profile_id", &self.profile_id)
            .field(
                "root_folder",
                &self.root_folder.as_ref().map(|_| "<hidden>"),
            )
            .finish()
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ClipExportRequest {
    pub item_id: String,
    pub start_secs: f64,
    pub end_secs: f64,
    pub burn_subs: bool,
    pub subtitle_index: Option<i32>,
    #[serde(default)]
    pub audio_index: Option<i32>,
    #[serde(default)]
    pub sub_delay_secs: Option<f64>,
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    /// Serializes `value` as a build without `new_fields` would have.
    fn legacy_json<T: Serialize>(value: &T, new_fields: &[&str]) -> Value {
        let mut raw = serde_json::to_value(value).unwrap();
        let map = raw.as_object_mut().unwrap();
        for field in new_fields {
            assert!(map.remove(*field).is_some(), "missing field {field}");
        }
        raw
    }

    #[test]
    fn video_badge_tiers_use_either_dimension() {
        for (width, height, expected) in [
            (Some(1920), Some(804), Some("1080p")),
            (Some(3840), Some(1600), Some("4K")),
            (Some(1280), Some(720), Some("720p")),
            (Some(720), Some(480), Some("480p")),
            (Some(1440), Some(1080), Some("1080p")),
            (Some(1280), Some(536), Some("720p")),
            (Some(3800), None, Some("4K")),
            (Some(3799), Some(1999), Some("1080p")),
            (Some(1799), Some(999), Some("720p")),
            (Some(1199), Some(679), Some("679p")),
            (None, Some(2000), Some("4K")),
            (Some(640), None, None),
        ] {
            let item = MediaItem {
                streams: vec![MediaStream {
                    stream_type: "Video".into(),
                    codec: "hevc".into(),
                    width,
                    height,
                    ..Default::default()
                }],
                ..Default::default()
            };
            let badge = item.video_badge().unwrap();
            let tier = badge.strip_suffix("HEVC").unwrap().strip_suffix(" · ");
            assert_eq!(tier, expected, "{width:?}x{height:?}");
        }
    }

    #[test]
    fn legacy_playback_snapshot_deserializes() {
        let old = PlaybackSnapshot {
            title: "Nichijou".into(),
            audio_index: Some(2),
            ..Default::default()
        };
        let raw = legacy_json(
            &old,
            &[
                "load_gen",
                "tracks",
                "stats",
                "eof_reached",
                "active_audio_jf_index",
                "active_sub_jf_index",
                "shader_preset",
                "hdr_tone_mapping",
            ],
        );
        let snap: PlaybackSnapshot = serde_json::from_value(raw).unwrap();
        assert_eq!(snap.title, "Nichijou");
        assert_eq!(snap.audio_index, Some(2));
        assert_eq!(snap.load_gen, 0);
        assert!(snap.tracks.is_empty());
        assert_eq!(snap.stats, PlaybackStats::default());
        assert!(!snap.eof_reached);
        assert_eq!(snap.active_audio_jf_index, None);
        assert_eq!(snap.active_sub_jf_index, None);
        assert_eq!(snap.shader_preset, ShaderPreset::Reference);
        assert_eq!(snap.hdr_tone_mapping, ToneMapping::Auto);
    }

    #[test]
    fn legacy_media_item_deserializes() {
        let old = MediaItem {
            id: "abc".into(),
            ..Default::default()
        };
        let raw = legacy_json(
            &old,
            &[
                "default_audio_index",
                "default_subtitle_index",
                "original_language",
                "media_source_id",
                "trickplay",
            ],
        );
        let item: MediaItem = serde_json::from_value(raw).unwrap();
        assert_eq!(item.id, "abc");
        assert_eq!(item.default_audio_index, None);
        assert_eq!(item.default_subtitle_index, None);
        assert_eq!(item.original_language, None);
        assert_eq!(item.media_source_id, None);
        assert_eq!(item.trickplay, None);
    }

    #[test]
    fn trickplay_info_round_trips_in_catalog_item() {
        let info = TrickplayInfo {
            width: 320,
            height: 180,
            tile_width: 10,
            tile_height: 10,
            thumbnail_count: 100,
            interval_ms: 10_000,
            media_source_id: "src".into(),
        };
        let item = MediaItem {
            id: "x".into(),
            trickplay: Some(info.clone()),
            ..Default::default()
        };
        let raw = serde_json::to_value(&item).unwrap();
        let back: MediaItem = serde_json::from_value(raw).unwrap();
        assert_eq!(back.trickplay, Some(info));
    }

    #[test]
    fn legacy_home_payload_deserializes_and_defaults() {
        let old = HomePayload {
            offline_mode: true,
            ..Default::default()
        };
        let raw = legacy_json(&old, &["from_requests", "favorites"]);
        let payload: HomePayload = serde_json::from_value(raw).unwrap();
        assert!(payload.offline_mode);
        assert!(payload.from_requests.is_empty());
        assert!(payload.favorites.is_empty());
        assert_eq!(HomePayload::default().last_sync_epoch_ms, 0);
    }

    #[test]
    fn seerr_request_download_eta_defaults_and_round_trips() {
        let item: SeerrRequestItem =
            serde_json::from_value(json!({"id": 1, "download_eta": "5m"})).unwrap();
        assert_eq!(item.download_eta.as_deref(), Some("5m"));
        let legacy: SeerrRequestItem = serde_json::from_value(json!({"id": 1})).unwrap();
        assert_eq!(legacy.download_eta, None);
    }

    #[test]
    fn playback_snapshot_shader_fields_round_trip() {
        let snap = PlaybackSnapshot {
            shader_preset: ShaderPreset::Anime4kB,
            hdr_tone_mapping: ToneMapping::Bt2446a,
            ..Default::default()
        };
        let raw = serde_json::to_string(&snap).unwrap();
        assert!(raw.contains("\"shader_preset\":\"anime4k_b\""));
        assert!(raw.contains("\"hdr_tone_mapping\":\"bt2446a\""));
        let back: PlaybackSnapshot = serde_json::from_str(&raw).unwrap();
        assert_eq!(back.shader_preset, ShaderPreset::Anime4kB);
        assert_eq!(back.hdr_tone_mapping, ToneMapping::Bt2446a);
    }

    #[test]
    fn playback_snapshot_round_trips_new_fields() {
        let snap = PlaybackSnapshot {
            load_gen: 7,
            tracks: vec![MpvTrack {
                id: 1,
                kind: "audio".into(),
                lang: Some("jpn".into()),
                selected: true,
                ff_index: Some(1),
                channels: Some(6),
                ..Default::default()
            }],
            stats: PlaybackStats {
                video_codec: "hevc".into(),
                fps: 23.976,
                ..Default::default()
            },
            eof_reached: true,
            active_audio_jf_index: Some(4),
            active_sub_jf_index: Some(6),
            ..Default::default()
        };
        let raw = serde_json::to_string(&snap).unwrap();
        let back: PlaybackSnapshot = serde_json::from_str(&raw).unwrap();
        assert_eq!(back.load_gen, 7);
        assert_eq!(back.tracks, snap.tracks);
        assert_eq!(back.stats, snap.stats);
        assert!(back.eof_reached);
        assert_eq!(back.active_audio_jf_index, Some(4));
        assert_eq!(back.active_sub_jf_index, Some(6));
    }

    #[test]
    fn native_track_fields_are_read_without_publishing_the_path() {
        let track: MpvTrack = serde_json::from_value(json!({
            "id": 4, "type": "sub", "external": true,
            "external-filename": "http://h/v?api_key=secret", "ff-index": 0,
            "forced": true, "default": true
        }))
        .unwrap();
        assert_eq!(track.kind, "sub");
        assert!(track.is_default && track.is_forced);
        assert_eq!(track.ff_index, Some(0));
        assert!(track.external_filename.is_some());
        assert!(!serde_json::to_string(&track).unwrap().contains("secret"));
    }

    #[test]
    fn partial_track_types_use_defaults() {
        let track: MpvTrack = serde_json::from_value(json!({"id": 3, "kind": "sub"})).unwrap();
        assert_eq!(
            track,
            MpvTrack {
                id: 3,
                kind: "sub".into(),
                ..Default::default()
            }
        );
        let sub: ExternalSubtitle = serde_json::from_value(json!({"jf_index": 2})).unwrap();
        assert_eq!(
            sub,
            ExternalSubtitle {
                jf_index: 2,
                ..Default::default()
            }
        );
    }

    #[test]
    fn seerr_read_dtos_default_missing_fields() {
        let card: SeerrSearchResult = serde_json::from_value(json!({"id": 7})).unwrap();
        assert_eq!(card.id, 7);
        assert!(card.media_type.is_empty());
        assert!(!card.is_in_library);
        let detail: SeerrDetail = serde_json::from_value(json!({})).unwrap();
        assert!(detail.seasons.is_empty());
        let item: SeerrRequestItem =
            serde_json::from_value(json!({"id": 3, "tmdb_id": 9})).unwrap();
        assert_eq!((item.id, item.tmdb_id), (3, 9));
        let payload: SeerrDiscoverPayload = serde_json::from_value(json!({})).unwrap();
        assert!(!payload.status.configured);
        let source: SeerrAuthSource = serde_json::from_value(json!("jellyfin_enhanced")).unwrap();
        assert!(matches!(source, SeerrAuthSource::JellyfinEnhanced));
        assert_eq!(serde_json::to_value(source).unwrap(), "jellyfin_enhanced");
    }

    #[test]
    fn seerr_debug_hides_root_folder() {
        let profile = SeerrProfileOption {
            name: "Standard".into(),
            root_folder: Some("/secret/root".into()),
            ..Default::default()
        };
        assert!(!format!("{profile:?}").contains("/secret/root"));
        let create = SeerrCreateRequest {
            media_type: "movie".into(),
            tmdb_id: 1,
            seasons: None,
            server_id: None,
            profile_id: None,
            root_folder: Some("/secret/root".into()),
        };
        assert!(!format!("{create:?}").contains("/secret/root"));
    }

    #[test]
    fn seerr_create_requires_identity_and_rejects_unknown() {
        assert!(
            serde_json::from_value::<SeerrCreateRequest>(json!({"media_type": "movie"})).is_err()
        );
        assert!(serde_json::from_value::<SeerrCreateRequest>(json!({"tmdb_id": 1})).is_err());
        assert!(
            serde_json::from_value::<SeerrCreateRequest>(
                json!({"media_type": "movie", "tmdb_id": 1, "user_id": 4})
            )
            .is_err()
        );
        let req: SeerrCreateRequest =
            serde_json::from_value(json!({"media_type": "movie", "tmdb_id": 1})).unwrap();
        assert!(req.seasons.is_none() && req.server_id.is_none() && req.profile_id.is_none());
        assert!(req.root_folder.is_none());
    }
}
