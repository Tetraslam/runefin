use std::collections::HashMap;
use std::time::Duration;

use anyhow::{Context, Result};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::config::sanitize_url_secrets;
use crate::models::{
    ApiKeyInfo, Chapter, JellyfinUser, LibraryView, MediaItem, MediaSegment, MediaStream,
    PersonCredit, PluginInfo, RemoteSearchResult, RemoteSession, ScheduledTask, ServerInfo,
    ServerLogFile, SyncPlayGroup, VirtualFolder, secs_to_ticks, ticks_to_secs,
};

/// `GET /Items/{id}/PlaybackInfo` for one user.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PlaybackInfo {
    pub play_session_id: Option<String>,
    /// Server reason (e.g. `"NoCompatibleStream"`) when no source is playable.
    pub error_code: Option<String>,
    pub media_sources: Vec<PlaybackMediaSource>,
}

/// One playable version of an item. Stream indexes are only meaningful within their own source.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PlaybackMediaSource {
    pub id: String,
    pub name: String,
    pub container: Option<String>,
    pub etag: Option<String>,
    /// Server default for the requested user, not evidence of a manual choice.
    pub default_audio_index: Option<i32>,
    /// As above; `-1` is passed through and means Off.
    pub default_subtitle_index: Option<i32>,
    pub streams: Vec<MediaStream>,
}

#[derive(Clone)]
pub struct JellyfinClient {
    base_url: String,
    api_key: String,
    device_id: String,
    auth_header: HeaderValue,
    http: reqwest::Client,
    streaming: reqwest::Client,
}

impl JellyfinClient {
    pub fn new(base_url: impl Into<String>, api_key: impl Into<String>) -> Result<Self> {
        let base_url = base_url.into().trim_end_matches('/').to_string();
        let api_key = api_key.into().trim().to_string();
        let device_id = format!("runefin-{}", hostname_slug());
        let auth_val = format!(
            "MediaBrowser Client=\"Runefin\", Device=\"{device_id}\", DeviceId=\"{device_id}\", Version=\"0.1.0\", Token=\"{api_key}\""
        );
        let mut auth_header = HeaderValue::from_str(&auth_val).context("invalid auth header")?;
        auth_header.set_sensitive(true);
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, auth_header.clone());
        let streaming = reqwest::Client::builder()
            .default_headers(headers.clone())
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(30))
            .build()
            .context("build streaming client")?;
        let http = reqwest::Client::builder()
            .default_headers(headers)
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(45))
            .pool_max_idle_per_host(8)
            .build()
            .context("build reqwest client")?;

        Ok(Self {
            base_url,
            api_key,
            device_id,
            auth_header,
            http,
            streaming,
        })
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn api_key(&self) -> &str {
        &self.api_key
    }

    pub fn device_id(&self) -> &str {
        &self.device_id
    }

    /// `Authorization: MediaBrowser …` value for callers that use their own HTTP client.
    /// Only send it to URLs under [`Self::base_url`].
    pub fn authorization_header(&self) -> HeaderValue {
        self.auth_header.clone()
    }

    /// Upstream URL of an external text subtitle. Carries no token, so fetch it with
    /// [`Self::authorization_header`]. Rejects malformed ids, negative indexes and codecs
    /// other than ASS/SSA, SRT and VTT. The caller must check that the stream is an
    /// external subtitle of this media source.
    pub fn external_subtitle_url(
        &self,
        item_id: &str,
        media_source_id: &str,
        stream_index: i32,
        codec: &str,
    ) -> Result<String> {
        require_id("item id", item_id)?;
        require_id("media source id", media_source_id)?;
        anyhow::ensure!(
            stream_index >= 0,
            "subtitle stream index must not be negative"
        );
        let ext = match codec.trim().to_ascii_lowercase().as_str() {
            "ass" | "ssa" => "ass",
            "subrip" | "srt" => "srt",
            "webvtt" | "vtt" => "vtt",
            _ => anyhow::bail!("unsupported external subtitle codec"),
        };
        Ok(format!(
            "{}/Videos/{item_id}/{media_source_id}/Subtitles/{stream_index}/0/Stream.{ext}",
            self.base_url
        ))
    }

    fn stream_url(&self, item_id: &str, media_source_id: &str, container: Option<&str>) -> String {
        let ext = container
            .and_then(|c| c.split(',').next())
            .map(str::trim)
            .filter(|s| {
                !s.is_empty() && s.len() <= 5 && s.chars().all(|ch| ch.is_ascii_alphanumeric())
            })
            .unwrap_or("mkv");
        format!(
            "{}/Videos/{}/stream.{}?static=true&MediaSourceId={}",
            self.base_url,
            urlencoding::encode(item_id),
            ext,
            urlencoding::encode(media_source_id),
        )
    }

    /// Header-authenticated direct play. Callers can add Range without exposing
    /// a credential to a downstream client, an error URL, or a redirect.
    pub fn stream_request(
        &self,
        item_id: &str,
        media_source_id: &str,
        container: Option<&str>,
        head: bool,
    ) -> Result<reqwest::RequestBuilder> {
        require_id("item id", item_id)?;
        require_id("media source id", media_source_id)?;
        let url = self.stream_url(item_id, media_source_id, container);
        let req = if head {
            self.streaming.head(url)
        } else {
            self.streaming.get(url)
        };
        Ok(req.header(reqwest::header::ACCEPT_ENCODING, "identity"))
    }

    /// Legacy callers that cannot send headers. Prefer `stream_request`.
    /// Never log or persist this URL or a transport error containing it.
    pub fn direct_stream_url(&self, item_id: &str, container: Option<&str>) -> String {
        format!(
            "{}&api_key={}",
            self.stream_url(item_id, item_id, container),
            urlencoding::encode(&self.api_key)
        )
    }

    pub fn image_url(
        &self,
        item_id: &str,
        image_type: &str,
        max_width: u32,
        max_height: Option<u32>,
        tag: Option<&str>,
    ) -> String {
        let mut u = format!(
            "{}/Items/{}/Images/{}?maxWidth={}&quality=90",
            self.base_url,
            urlencoding::encode(item_id),
            urlencoding::encode(image_type),
            max_width,
        );
        if let Some(h) = max_height {
            u.push_str(&format!("&maxHeight={h}"));
        }
        if let Some(t) = tag {
            u.push_str(&format!("&tag={}", urlencoding::encode(t)));
        }
        u
    }

    pub async fn download_image_bytes(
        &self,
        item_id: &str,
        image_type: &str,
        max_width: u32,
        max_height: Option<u32>,
        tag: Option<&str>,
    ) -> Result<Vec<u8>> {
        let url = self.image_url(item_id, image_type, max_width, max_height, tag);
        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(reqwest::Error::without_url)?;
        let bytes = resp.bytes().await.map_err(reqwest::Error::without_url)?;
        Ok(bytes.to_vec())
    }

    /// Downloads one JPEG tile sheet frame of Jellyfin trickplay previews.
    /// Uses header auth like every other request and never puts a token in the URL.
    pub async fn fetch_trickplay_tile(
        &self,
        item_id: &str,
        media_source_id: &str,
        width: u32,
        tile_index: u32,
    ) -> Result<Vec<u8>> {
        require_id("item id", item_id)?;
        require_id("media source id", media_source_id)?;
        anyhow::ensure!(width > 0, "trickplay width must not be zero");
        let url = format!(
            "{}/Videos/{}/Trickplay/{width}/{tile_index}.jpg?mediaSourceId={}",
            self.base_url,
            urlencoding::encode(item_id),
            urlencoding::encode(media_source_id),
        );
        let label = format!(
            "GET /Videos/{}/Trickplay/{width}/{tile_index}.jpg",
            urlencoding::encode(item_id)
        );
        let resp = self.send(&label, self.http.get(url)).await?;
        let bytes = resp
            .bytes()
            .await
            .map_err(reqwest::Error::without_url)
            .with_context(|| self.redact(&label))?;
        Ok(bytes.to_vec())
    }

    fn redact(&self, text: &str) -> String {
        let text = if self.api_key.is_empty() {
            text.to_string()
        } else {
            text.replace(&self.api_key, "REDACTED")
                .replace(&*urlencoding::encode(&self.api_key), "REDACTED")
        };
        sanitize_url_secrets(&text)
    }

    /// Sends a request; `label` names it in errors, which never contain the URL or token.
    /// Never echo an upstream body: it may contain passwords or third-party tokens.
    async fn send(&self, label: &str, req: reqwest::RequestBuilder) -> Result<reqwest::Response> {
        let resp = req
            .send()
            .await
            .map_err(reqwest::Error::without_url)
            .with_context(|| self.redact(label))?;
        let status = resp.status();
        if status.is_success() {
            return Ok(resp);
        }
        anyhow::bail!("{} failed ({status})", self.redact(label))
    }

    async fn get_json(&self, path: &str) -> Result<Value> {
        let req = self.http.get(format!("{}{path}", self.base_url));
        let resp = self.send(&format!("GET {path}"), req).await?;
        resp.json()
            .await
            .map_err(reqwest::Error::without_url)
            .with_context(|| self.redact(&format!("decode JSON from {path}")))
    }

    async fn post_json(&self, path: &str, body: Option<Value>) -> Result<Value> {
        let mut req = self.http.post(format!("{}{path}", self.base_url));
        if let Some(b) = body {
            req = req.header(CONTENT_TYPE, "application/json").json(&b);
        }
        let resp = self.send(&format!("POST {path}"), req).await?;
        let text = resp.text().await.map_err(reqwest::Error::without_url)?;
        if text.trim().is_empty() {
            Ok(Value::Null)
        } else {
            Ok(serde_json::from_str(&text).unwrap_or(Value::String(text)))
        }
    }

    async fn delete_req(&self, path: &str) -> Result<()> {
        let req = self.http.delete(format!("{}{path}", self.base_url));
        self.send(&format!("DELETE {path}"), req).await?;
        Ok(())
    }

    // ---- Users & Server Info ----

    pub async fn server_info(&self) -> Result<ServerInfo> {
        let v = self.get_json("/System/Info").await?;
        Ok(ServerInfo {
            id: str_field(&v, "Id"),
            server_name: str_field(&v, "ServerName"),
            version: str_field(&v, "Version"),
            operating_system: str_field(&v, "OperatingSystem"),
            local_address: str_field(&v, "LocalAddress"),
            has_pending_restart: v
                .get("HasPendingRestart")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            can_self_restart: v
                .get("CanSelfRestart")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        })
    }

    pub async fn list_users(&self) -> Result<Vec<JellyfinUser>> {
        let v = self.get_json("/Users").await?;
        let arr = v.as_array().cloned().unwrap_or_default();
        Ok(arr.iter().map(parse_user).collect())
    }

    pub async fn resolve_user_id(&self, username: &str) -> Result<String> {
        let users = self.list_users().await?;
        users
            .iter()
            .find(|u| u.name.eq_ignore_ascii_case(username))
            .map(|u| u.id.clone())
            .with_context(|| format!("Jellyfin user '{username}' not found"))
    }

    // ---- Libraries & Catalog ----

    pub async fn user_views(&self, user_id: &str) -> Result<Vec<LibraryView>> {
        let v = self
            .get_json(&format!("/Users/{}/Views", urlencoding::encode(user_id)))
            .await?;
        let items = v
            .get("Items")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        Ok(items
            .iter()
            .map(|it| {
                let name = str_field(it, "Name");
                let ctype = str_field(it, "CollectionType");
                let is_youtube = name.to_ascii_lowercase().contains("youtube");
                LibraryView {
                    id: str_field(it, "Id"),
                    name,
                    collection_type: if is_youtube { "youtube".into() } else { ctype },
                    is_youtube,
                    item_count: it.get("ChildCount").and_then(Value::as_i64).unwrap_or(0),
                }
            })
            .collect())
    }

    pub async fn fetch_library_items(
        &self,
        user_id: &str,
        library: &LibraryView,
    ) -> Result<Vec<MediaItem>> {
        let fields = "Overview,Genres,Studios,People,Tags,ProviderIds,Path,DateCreated,PremiereDate,MediaStreams,MediaSources,Chapters,Trickplay,ChildCount,OriginalTitle,OfficialRating,CommunityRating";
        let mut out = Vec::new();
        let mut start_index = 0usize;
        let limit = 250usize;
        loop {
            let path = format!(
                "/Users/{}/Items?ParentId={}&Recursive=true&IncludeItemTypes=Movie,Series,Season,Episode,Video&Fields={}&StartIndex={}&Limit={}",
                urlencoding::encode(user_id),
                urlencoding::encode(&library.id),
                fields,
                start_index,
                limit
            );
            let v = self.get_json(&path).await?;
            let total = v
                .get("TotalRecordCount")
                .and_then(Value::as_u64)
                .unwrap_or(0) as usize;
            let items = v
                .get("Items")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let batch_len = items.len();
            for raw in &items {
                out.push(parse_item_with_library(raw, Some(library)));
            }
            start_index += batch_len;
            if batch_len == 0 || start_index >= total {
                break;
            }
        }
        Ok(out)
    }

    pub async fn fetch_item(&self, user_id: &str, item_id: &str) -> Result<MediaItem> {
        let path = format!(
            "/Users/{}/Items/{}",
            urlencoding::encode(user_id),
            urlencoding::encode(item_id)
        );
        let v = self.get_json(&path).await?;
        Ok(parse_item(&v))
    }

    /// Reads the server's per-user track defaults and every media source for `item_id`.
    pub async fn fetch_playback_info(&self, user_id: &str, item_id: &str) -> Result<PlaybackInfo> {
        require_id("user id", user_id)?;
        require_id("item id", item_id)?;
        let v = self
            .get_json(&format!("/Items/{item_id}/PlaybackInfo?userId={user_id}"))
            .await?;
        parse_playback_info(&v)
    }

    pub async fn fetch_media_segments(&self, item_id: &str) -> Vec<MediaSegment> {
        let path = format!("/MediaSegments/{}", urlencoding::encode(item_id));
        let Ok(v) = self.get_json(&path).await else {
            return Vec::new();
        };
        let arr = v
            .get("Items")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        arr.iter()
            .filter_map(|seg| {
                let start = seg.get("StartTicks").and_then(Value::as_i64)?;
                let end = seg.get("EndTicks").and_then(Value::as_i64)?;
                let kind = str_field(seg, "Type");
                if kind.is_empty() || end <= start {
                    return None;
                }
                Some(MediaSegment {
                    id: str_field(seg, "Id"),
                    kind,
                    start_secs: ticks_to_secs(start),
                    end_secs: ticks_to_secs(end),
                    source: "jellyfin".into(),
                })
            })
            .collect()
    }

    pub async fn fetch_user_played_ids(&self, user_id: &str) -> Result<Vec<String>> {
        let path = format!(
            "/Users/{}/Items?Recursive=true&Filters=IsPlayed&IncludeItemTypes=Movie,Episode,Video&Fields=BasicSyncInfo&Limit=2000",
            urlencoding::encode(user_id)
        );
        let v = self.get_json(&path).await?;
        let arr = v
            .get("Items")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        Ok(arr
            .iter()
            .map(|i| str_field(i, "Id"))
            .filter(|s| !s.is_empty())
            .collect())
    }

    // ---- Progress & Playback Reporting ----

    pub async fn report_playing_start(
        &self,
        item_id: &str,
        position_secs: f64,
        audio_index: Option<i32>,
        subtitle_index: Option<i32>,
    ) -> Result<()> {
        let body = json!({
            "ItemId": item_id,
            "MediaSourceId": item_id,
            "PositionTicks": secs_to_ticks(position_secs),
            "IsPaused": false,
            "PlayMethod": "DirectPlay",
            "CanSeek": true,
            "AudioStreamIndex": audio_index,
            "SubtitleStreamIndex": subtitle_index,
        });
        let _ = self.post_json("/Sessions/Playing", Some(body)).await?;
        Ok(())
    }

    pub async fn report_playing_progress(
        &self,
        item_id: &str,
        position_secs: f64,
        paused: bool,
        audio_index: Option<i32>,
        subtitle_index: Option<i32>,
    ) -> Result<()> {
        let body = json!({
            "ItemId": item_id,
            "MediaSourceId": item_id,
            "PositionTicks": secs_to_ticks(position_secs),
            "IsPaused": paused,
            "PlayMethod": "DirectPlay",
            "CanSeek": true,
            "AudioStreamIndex": audio_index,
            "SubtitleStreamIndex": subtitle_index,
        });
        let _ = self
            .post_json("/Sessions/Playing/Progress", Some(body))
            .await?;
        Ok(())
    }

    pub async fn report_playing_stopped(&self, item_id: &str, position_secs: f64) -> Result<()> {
        let body = json!({
            "ItemId": item_id,
            "MediaSourceId": item_id,
            "PositionTicks": secs_to_ticks(position_secs),
        });
        let _ = self
            .post_json("/Sessions/Playing/Stopped", Some(body))
            .await?;
        Ok(())
    }

    pub async fn set_played(&self, user_id: &str, item_id: &str, played: bool) -> Result<()> {
        let path = format!(
            "/Users/{}/PlayedItems/{}",
            urlencoding::encode(user_id),
            urlencoding::encode(item_id)
        );
        if played {
            let _ = self.post_json(&path, None).await?;
        } else {
            self.delete_req(&path).await?;
        }
        Ok(())
    }

    pub async fn set_favorite(&self, user_id: &str, item_id: &str, favorite: bool) -> Result<()> {
        let path = format!(
            "/Users/{}/FavoriteItems/{}",
            urlencoding::encode(user_id),
            urlencoding::encode(item_id)
        );
        if favorite {
            let _ = self.post_json(&path, None).await?;
        } else {
            self.delete_req(&path).await?;
        }
        Ok(())
    }

    // ---- Remote Sessions & Cast ----

    pub async fn list_sessions(&self) -> Result<Vec<RemoteSession>> {
        let v = self.get_json("/Sessions").await?;
        let arr = v.as_array().cloned().unwrap_or_default();
        Ok(arr.iter().map(parse_session).collect())
    }

    pub async fn cast_play_items(
        &self,
        session_id: &str,
        item_ids: &[String],
        start_secs: Option<f64>,
    ) -> Result<()> {
        self.cast_play_items_with_tracks(session_id, item_ids, start_secs, None, None)
            .await
    }

    /// Track indices here belong to Jellyfin, never to the sending mpv instance.
    pub async fn cast_play_items_with_tracks(
        &self,
        session_id: &str,
        item_ids: &[String],
        start_secs: Option<f64>,
        audio_index: Option<i32>,
        subtitle_index: Option<i32>,
    ) -> Result<()> {
        anyhow::ensure!(
            audio_index.is_none_or(|i| i >= 0) && subtitle_index.is_none_or(|i| i >= -1),
            "invalid stream index"
        );
        let ids = item_ids.join(",");
        let mut path = format!(
            "/Sessions/{}/Playing?playCommand=PlayNow&itemIds={}",
            urlencoding::encode(session_id),
            urlencoding::encode(&ids)
        );
        if let Some(s) = start_secs {
            path.push_str(&format!("&startPositionTicks={}", secs_to_ticks(s)));
        }
        if let Some(i) = audio_index {
            path.push_str(&format!("&audioStreamIndex={i}"));
        }
        if let Some(i) = subtitle_index {
            path.push_str(&format!("&subtitleStreamIndex={i}"));
        }
        let _ = self.post_json(&path, None).await?;
        Ok(())
    }

    pub async fn cast_playstate(
        &self,
        session_id: &str,
        command: &str,
        seek_secs: Option<f64>,
    ) -> Result<()> {
        let mut path = format!(
            "/Sessions/{}/Playing/{}",
            urlencoding::encode(session_id),
            urlencoding::encode(command)
        );
        if let Some(s) = seek_secs {
            path.push_str(&format!("?seekPositionTicks={}", secs_to_ticks(s)));
        }
        let _ = self.post_json(&path, None).await?;
        Ok(())
    }

    /// Success means the server accepted the command, not that the client obeyed it.
    pub async fn cast_stop(&self, session_id: &str) -> Result<()> {
        require_id("session id", session_id)?;
        self.cast_playstate(session_id, "Stop", None).await
    }

    /// `volume` is 0–100. Check that the session advertises `SetVolume` first; the server
    /// accepts the command either way.
    pub async fn cast_set_volume(&self, session_id: &str, volume: u8) -> Result<()> {
        require_id("session id", session_id)?;
        anyhow::ensure!(volume <= 100, "volume must be between 0 and 100");
        // GeneralCommand arguments are a string map, so the number must be quoted.
        self.post_json(
            &format!("/Sessions/{session_id}/Command"),
            Some(json!({ "Name": "SetVolume", "Arguments": { "Volume": volume.to_string() } })),
        )
        .await?;
        Ok(())
    }

    pub async fn cast_message(&self, session_id: &str, header: &str, text: &str) -> Result<()> {
        let path = format!("/Sessions/{}/Message", urlencoding::encode(session_id));
        let _ = self
            .post_json(
                &path,
                Some(json!({ "Header": header, "Text": text, "TimeoutMs": 5000 })),
            )
            .await?;
        Ok(())
    }

    // ---- SyncPlay ----

    pub async fn syncplay_list(&self) -> Result<Vec<SyncPlayGroup>> {
        let v = self.get_json("/SyncPlay/List").await?;
        let arr = v.as_array().cloned().unwrap_or_default();
        Ok(arr
            .iter()
            .map(|g| SyncPlayGroup {
                group_id: str_field(g, "GroupId"),
                group_name: str_field(g, "GroupName"),
                state: str_field(g, "State"),
                participants: g
                    .get("Participants")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(ToString::to_string)
                            .collect()
                    })
                    .unwrap_or_default(),
                last_updated_at: str_field(g, "LastUpdatedAt"),
            })
            .collect())
    }

    pub async fn syncplay_create(&self, group_name: &str) -> Result<Value> {
        self.post_json("/SyncPlay/New", Some(json!({ "GroupName": group_name })))
            .await
    }

    pub async fn syncplay_join(&self, group_id: &str) -> Result<()> {
        let _ = self
            .post_json("/SyncPlay/Join", Some(json!({ "GroupId": group_id })))
            .await?;
        Ok(())
    }

    pub async fn syncplay_leave(&self) -> Result<()> {
        let _ = self.post_json("/SyncPlay/Leave", None).await?;
        Ok(())
    }

    pub async fn syncplay_play(&self) -> Result<()> {
        let _ = self.post_json("/SyncPlay/Unpause", None).await?;
        Ok(())
    }

    pub async fn syncplay_pause(&self) -> Result<()> {
        let _ = self.post_json("/SyncPlay/Pause", None).await?;
        Ok(())
    }

    pub async fn syncplay_seek(&self, secs: f64) -> Result<()> {
        let _ = self
            .post_json(
                "/SyncPlay/Seek",
                Some(json!({ "PositionTicks": secs_to_ticks(secs) })),
            )
            .await?;
        Ok(())
    }

    // ---- Admin API ----

    pub async fn admin_refresh_libraries(&self) -> Result<()> {
        let _ = self.post_json("/Library/Refresh", None).await?;
        Ok(())
    }

    pub async fn admin_virtual_folders(&self) -> Result<Vec<VirtualFolder>> {
        let v = self.get_json("/Library/VirtualFolders").await?;
        let arr = v.as_array().cloned().unwrap_or_default();
        Ok(arr
            .iter()
            .map(|f| VirtualFolder {
                name: str_field(f, "Name"),
                collection_type: f
                    .get("CollectionType")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                item_id: str_field(f, "ItemId"),
                locations: f
                    .get("Locations")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(ToString::to_string)
                            .collect()
                    })
                    .unwrap_or_default(),
            })
            .collect())
    }

    pub async fn admin_scheduled_tasks(&self) -> Result<Vec<ScheduledTask>> {
        let v = self.get_json("/ScheduledTasks?isHidden=false").await?;
        let arr = v.as_array().cloned().unwrap_or_default();
        Ok(arr
            .iter()
            .map(|t| ScheduledTask {
                id: str_field(t, "Id"),
                name: str_field(t, "Name"),
                category: str_field(t, "Category"),
                description: str_field(t, "Description"),
                state: str_field(t, "State"),
                current_progress_percentage: t
                    .get("CurrentProgressPercentage")
                    .and_then(Value::as_f64),
                last_execution_status: t
                    .get("LastExecutionResult")
                    .and_then(|r| r.get("Status"))
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                last_execution_end: t
                    .get("LastExecutionResult")
                    .and_then(|r| r.get("EndTimeUtc"))
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
            })
            .collect())
    }

    pub async fn admin_run_task(&self, task_id: &str) -> Result<()> {
        let path = format!("/ScheduledTasks/Running/{}", urlencoding::encode(task_id));
        let _ = self.post_json(&path, None).await?;
        Ok(())
    }

    pub async fn admin_stop_task(&self, task_id: &str) -> Result<()> {
        let path = format!("/ScheduledTasks/Running/{}", urlencoding::encode(task_id));
        self.delete_req(&path).await
    }

    pub async fn admin_create_user(&self, name: &str, password: &str) -> Result<JellyfinUser> {
        let v = self
            .post_json(
                "/Users/New",
                Some(json!({ "Name": name, "Password": password })),
            )
            .await?;
        Ok(parse_user(&v))
    }

    pub async fn admin_delete_user(&self, user_id: &str) -> Result<()> {
        self.delete_req(&format!("/Users/{}", urlencoding::encode(user_id)))
            .await
    }

    /// Sets a new password and signs the user out of their devices.
    pub async fn admin_reset_user_password(&self, user_id: &str, new_password: &str) -> Result<()> {
        // Jellyfin falls back to the calling user when `userId` is empty.
        require_id("user id", user_id)?;
        anyhow::ensure!(
            !new_password.trim().is_empty(),
            "password must not be blank"
        );
        let path = format!("/Users/Password?userId={user_id}");
        // `ResetPassword: true` would blank the password instead of setting it.
        let req = self
            .http
            .post(format!("{}{path}", self.base_url))
            .json(&json!({ "NewPw": new_password }));
        self.send(&format!("POST {path}"), req).await?;
        Ok(())
    }

    pub async fn admin_update_user_policy(
        &self,
        user_id: &str,
        is_admin: Option<bool>,
        is_disabled: Option<bool>,
        enable_video_transcoding: Option<bool>,
        enable_remote_access: Option<bool>,
    ) -> Result<()> {
        // Fetch current policy first so we never clobber untouched fields.
        let current = self
            .get_json(&format!("/Users/{}", urlencoding::encode(user_id)))
            .await?;
        let mut policy = current.get("Policy").cloned().unwrap_or_else(|| json!({}));
        if let Some(obj) = policy.as_object_mut() {
            if let Some(v) = is_admin {
                obj.insert("IsAdministrator".into(), json!(v));
            }
            if let Some(v) = is_disabled {
                obj.insert("IsDisabled".into(), json!(v));
            }
            if let Some(v) = enable_video_transcoding {
                obj.insert("EnableVideoPlaybackTranscoding".into(), json!(v));
            }
            if let Some(v) = enable_remote_access {
                obj.insert("EnableRemoteAccess".into(), json!(v));
            }
        }
        let _ = self
            .post_json(
                &format!("/Users/{}/Policy", urlencoding::encode(user_id)),
                Some(policy),
            )
            .await?;
        Ok(())
    }

    pub async fn admin_list_api_keys(&self) -> Result<Vec<ApiKeyInfo>> {
        let v = self.get_json("/Auth/Keys").await?;
        let arr = v
            .get("Items")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        Ok(arr
            .iter()
            .map(|k| ApiKeyInfo {
                access_token: str_field(k, "AccessToken"),
                app_name: str_field(k, "AppName"),
                date_created: str_field(k, "DateCreated"),
                is_active: k.get("IsActive").and_then(Value::as_bool).unwrap_or(true),
            })
            .collect())
    }

    pub async fn admin_create_api_key(&self, app_name: &str) -> Result<()> {
        let path = format!("/Auth/Keys?app={}", urlencoding::encode(app_name));
        let _ = self.post_json(&path, None).await?;
        Ok(())
    }

    pub async fn admin_revoke_api_key(&self, key: &str) -> Result<()> {
        // The path itself is the secret, so keep it out of the error label.
        let req = self.http.delete(format!(
            "{}/Auth/Keys/{}",
            self.base_url,
            urlencoding::encode(key)
        ));
        self.send("DELETE /Auth/Keys/REDACTED", req).await?;
        Ok(())
    }

    pub async fn admin_list_plugins(&self) -> Result<Vec<PluginInfo>> {
        let v = self.get_json("/Plugins").await?;
        let arr = v.as_array().cloned().unwrap_or_default();
        Ok(arr
            .iter()
            .map(|p| PluginInfo {
                id: str_field(p, "Id"),
                name: str_field(p, "Name"),
                version: str_field(p, "Version"),
                status: str_field(p, "Status"),
                description: str_field(p, "Description"),
            })
            .collect())
    }

    /// Reads the named enabled plugin's configuration and projects only the Seerr fields.
    /// The raw configuration is never returned.
    pub(crate) async fn fetch_plugin_config_by_name(&self, name: &str) -> Result<Option<Value>> {
        let plugins = self.admin_list_plugins().await?;
        let mut matching = plugins.iter().filter(|plugin| {
            plugin.name.trim() == name
                && matches!(
                    plugin.status.trim().to_ascii_lowercase().as_str(),
                    "" | "active" | "enabled"
                )
        });
        let Some(plugin) = matching.next() else {
            return Ok(None);
        };
        anyhow::ensure!(
            matching.next().is_none(),
            "multiple enabled plugins named {name}"
        );
        let id = plugin.id.trim();
        anyhow::ensure!(is_plugin_uuid(id), "plugin {name} has an invalid id");
        let config = self
            .get_json(&format!("/Plugins/{id}/Configuration"))
            .await?;
        let Some(map) = config.as_object() else {
            return Ok(None);
        };
        if map.get("JellyseerrEnabled").and_then(Value::as_bool) != Some(true) {
            return Ok(None);
        }
        let Some(api_key) = map
            .get("JellyseerrApiKey")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|key| !key.is_empty())
        else {
            return Ok(None);
        };
        let mappings = map
            .get("JellyseerrUrlMappings")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty());
        Ok(Some(json!({
            "JellyseerrEnabled": true,
            "JellyseerrApiKey": api_key,
            "JellyseerrUrlMappings": mappings,
        })))
    }

    pub async fn admin_list_logs(&self) -> Result<Vec<ServerLogFile>> {
        let v = self.get_json("/System/Logs").await?;
        let arr = v.as_array().cloned().unwrap_or_default();
        Ok(arr
            .iter()
            .map(|l| ServerLogFile {
                name: str_field(l, "Name"),
                date_created: str_field(l, "DateCreated"),
                date_modified: str_field(l, "DateModified"),
                size: l.get("Size").and_then(Value::as_u64).unwrap_or(0),
            })
            .collect())
    }

    pub async fn admin_read_log(&self, name: &str, tail_lines: usize) -> Result<String> {
        let url = format!(
            "{}/System/Logs/Log?name={}",
            self.base_url,
            urlencoding::encode(name)
        );
        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(reqwest::Error::without_url)?;
        let text = self.redact(&resp.text().await.map_err(reqwest::Error::without_url)?);
        if tail_lines == 0 {
            return Ok(text);
        }
        let lines: Vec<&str> = text.lines().collect();
        let start = lines.len().saturating_sub(tail_lines);
        Ok(lines[start..].join("\n"))
    }

    pub async fn admin_remote_search(
        &self,
        item_type: &str,
        name: &str,
        year: Option<i32>,
    ) -> Result<Vec<RemoteSearchResult>> {
        let endpoint = match item_type {
            "Series" => "/Items/RemoteSearch/Series",
            _ => "/Items/RemoteSearch/Movie",
        };
        let mut info = json!({ "Name": name });
        if let Some(y) = year {
            info["Year"] = json!(y);
        }
        let v = self
            .post_json(
                endpoint,
                Some(json!({ "SearchInfo": info, "IncludeDisabledProviders": false })),
            )
            .await?;
        let arr = v.as_array().cloned().unwrap_or_default();
        Ok(arr
            .iter()
            .map(|r| {
                let mut pids = HashMap::new();
                if let Some(obj) = r.get("ProviderIds").and_then(Value::as_object) {
                    for (k, val) in obj {
                        if let Some(s) = val.as_str() {
                            pids.insert(k.clone(), s.to_string());
                        }
                    }
                }
                RemoteSearchResult {
                    name: str_field(r, "Name"),
                    production_year: r
                        .get("ProductionYear")
                        .and_then(Value::as_i64)
                        .map(|n| n as i32),
                    overview: r
                        .get("Overview")
                        .and_then(Value::as_str)
                        .map(ToString::to_string),
                    image_url: r
                        .get("ImageUrl")
                        .and_then(Value::as_str)
                        .map(ToString::to_string),
                    search_provider_name: str_field(r, "SearchProviderName"),
                    provider_ids: pids,
                }
            })
            .collect())
    }

    pub async fn admin_apply_remote_search(
        &self,
        item_id: &str,
        result: &RemoteSearchResult,
        replace_images: bool,
    ) -> Result<()> {
        let path = format!(
            "/Items/RemoteSearch/Apply/{}?replaceAllImages={}",
            urlencoding::encode(item_id),
            replace_images
        );
        let body = json!({
            "Name": result.name,
            "ProductionYear": result.production_year,
            "Overview": result.overview,
            "ImageUrl": result.image_url,
            "SearchProviderName": result.search_provider_name,
            "ProviderIds": result.provider_ids,
        });
        let _ = self.post_json(&path, Some(body)).await?;
        Ok(())
    }

    /// Ask Jellyfin to discover new sidecars without replacing user metadata or images.
    pub async fn refresh_item_streams(&self, item_id: &str) -> Result<()> {
        require_id("item id", item_id)?;
        self.post_json(&format!("/Items/{item_id}/Refresh?MetadataRefreshMode=Default&ImageRefreshMode=None&ReplaceAllMetadata=false"), None).await?;
        Ok(())
    }

    pub async fn admin_refresh_item(&self, item_id: &str, replace_images: bool) -> Result<()> {
        let path = format!(
            "/Items/{}/Refresh?MetadataRefreshMode=FullRefresh&ImageRefreshMode=FullRefresh&ReplaceAllMetadata=true&ReplaceAllImages={}",
            urlencoding::encode(item_id),
            replace_images
        );
        let _ = self.post_json(&path, None).await?;
        Ok(())
    }
}

/// Accepts compact or hyphenated UUIDs only, so a plugin id is safe to interpolate.
fn is_plugin_uuid(id: &str) -> bool {
    let bytes = id.as_bytes();
    (bytes.len() == 32 || bytes.len() == 36)
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_hexdigit() || *byte == b'-')
        && uuid::Uuid::parse_str(id).is_ok()
}

fn str_field(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn opt_str_field(v: &Value, key: &str) -> Option<String> {
    v.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn parse_user(u: &Value) -> JellyfinUser {
    let policy = u.get("Policy");
    JellyfinUser {
        id: str_field(u, "Id"),
        name: str_field(u, "Name"),
        is_admin: policy
            .and_then(|p| p.get("IsAdministrator"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
        is_disabled: policy
            .and_then(|p| p.get("IsDisabled"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
        is_hidden: policy
            .and_then(|p| p.get("IsHidden"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
        enable_video_transcoding: policy
            .and_then(|p| p.get("EnableVideoPlaybackTranscoding"))
            .and_then(Value::as_bool)
            .unwrap_or(true),
        enable_audio_transcoding: policy
            .and_then(|p| p.get("EnableAudioPlaybackTranscoding"))
            .and_then(Value::as_bool)
            .unwrap_or(true),
        enable_remote_access: policy
            .and_then(|p| p.get("EnableRemoteAccess"))
            .and_then(Value::as_bool)
            .unwrap_or(true),
        enable_content_downloading: policy
            .and_then(|p| p.get("EnableContentDownloading"))
            .and_then(Value::as_bool)
            .unwrap_or(true),
        last_activity_date: opt_str_field(u, "LastActivityDate"),
    }
}

fn parse_session(s: &Value) -> RemoteSession {
    let np = s.get("NowPlayingItem");
    let ps = s.get("PlayState");
    let ti = s.get("TranscodingInfo").filter(|v| v.is_object());
    let play_method = ps
        .and_then(|p| p.get("PlayMethod"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let is_transcoding = ti.is_some() || play_method.eq_ignore_ascii_case("Transcode");
    let transcode_reasons = ti
        .and_then(|t| t.get("TranscodeReasons"))
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();

    RemoteSession {
        id: str_field(s, "Id"),
        user_id: opt_str_field(s, "UserId"),
        user_name: str_field(s, "UserName"),
        client: str_field(s, "Client"),
        device_name: str_field(s, "DeviceName"),
        device_id: str_field(s, "DeviceId"),
        now_playing_id: np.and_then(|i| opt_str_field(i, "Id")),
        now_playing_name: np.and_then(|i| opt_str_field(i, "Name")),
        now_playing_series: np.and_then(|i| opt_str_field(i, "SeriesName")),
        position_secs: ps
            .and_then(|p| p.get("PositionTicks"))
            .and_then(Value::as_i64)
            .map(ticks_to_secs)
            .unwrap_or(0.0),
        runtime_secs: np
            .and_then(|i| i.get("RunTimeTicks"))
            .and_then(Value::as_i64)
            .map(ticks_to_secs)
            .unwrap_or(0.0),
        is_paused: ps
            .and_then(|p| p.get("IsPaused"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
        play_method,
        is_transcoding,
        transcode_reasons,
        transcode_video_codec: ti.and_then(|t| opt_str_field(t, "VideoCodec")),
        transcode_audio_codec: ti.and_then(|t| opt_str_field(t, "AudioCodec")),
        transcode_fps: ti
            .and_then(|t| t.get("Framerate"))
            .and_then(Value::as_f64)
            .map(|f| f as f32),
        supports_remote_control: s
            .get("SupportsRemoteControl")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        supported_commands: s
            .get("SupportedCommands")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            }),
        volume_level: ps
            .and_then(|p| opt_i32_field(p, "VolumeLevel"))
            .filter(|v| (0..=100).contains(v))
            .map(|v| v as u8),
        is_muted: ps.and_then(|p| p.get("IsMuted")).and_then(Value::as_bool),
        audio_stream_index: ps.and_then(|p| opt_i32_field(p, "AudioStreamIndex")),
        subtitle_stream_index: ps.and_then(|p| opt_i32_field(p, "SubtitleStreamIndex")),
        last_activity: str_field(s, "LastActivityDate"),
    }
}

/// Rejects anything that could change the path or query it is placed in.
fn require_id(what: &str, id: &str) -> Result<()> {
    anyhow::ensure!(
        !id.is_empty()
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
        "invalid {what}"
    );
    Ok(())
}

fn opt_i32_field(v: &Value, key: &str) -> Option<i32> {
    v.get(key)
        .and_then(Value::as_i64)
        .and_then(|n| i32::try_from(n).ok())
}

fn parse_stream(s: &Value) -> Option<MediaStream> {
    Some(MediaStream {
        index: opt_i32_field(s, "Index").filter(|&i| i >= 0)?,
        stream_type: str_field(s, "Type"),
        codec: str_field(s, "Codec"),
        language: opt_str_field(s, "Language"),
        title: opt_str_field(s, "Title"),
        display_title: opt_str_field(s, "DisplayTitle")
            .or_else(|| opt_str_field(s, "Title"))
            .unwrap_or_else(|| str_field(s, "Codec")),
        is_original: s
            .get("IsOriginal")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        is_default: s.get("IsDefault").and_then(Value::as_bool).unwrap_or(false),
        is_forced: s.get("IsForced").and_then(Value::as_bool).unwrap_or(false),
        is_external: s
            .get("IsExternal")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        is_hearing_impaired: s
            .get("IsHearingImpaired")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        channels: s.get("Channels").and_then(Value::as_i64).map(|n| n as i32),
        bit_depth: s.get("BitDepth").and_then(Value::as_i64).map(|n| n as i32),
        width: s.get("Width").and_then(Value::as_i64).map(|n| n as i32),
        height: s.get("Height").and_then(Value::as_i64).map(|n| n as i32),
        video_range: opt_str_field(s, "VideoRange"),
        video_range_type: opt_str_field(s, "VideoRangeType"),
        bit_rate: s.get("BitRate").and_then(Value::as_i64),
        // May embed credentials; use `external_subtitle_url` instead.
        delivery_url: None,
    })
}

fn parse_playback_info(v: &Value) -> Result<PlaybackInfo> {
    let sources = v
        .get("MediaSources")
        .and_then(Value::as_array)
        .context("PlaybackInfo response has no MediaSources")?;
    Ok(PlaybackInfo {
        play_session_id: opt_str_field(v, "PlaySessionId"),
        error_code: opt_str_field(v, "ErrorCode"),
        media_sources: sources
            .iter()
            .map(|s| PlaybackMediaSource {
                id: str_field(s, "Id"),
                name: str_field(s, "Name"),
                container: opt_str_field(s, "Container"),
                etag: opt_str_field(s, "ETag"),
                default_audio_index: opt_i32_field(s, "DefaultAudioStreamIndex"),
                default_subtitle_index: opt_i32_field(s, "DefaultSubtitleStreamIndex"),
                streams: s
                    .get("MediaStreams")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(parse_stream).collect())
                    .unwrap_or_default(),
            })
            .collect(),
    })
}

pub fn parse_item(raw: &Value) -> MediaItem {
    parse_item_with_library(raw, None)
}

fn parse_item_with_library(raw: &Value, library: Option<&LibraryView>) -> MediaItem {
    let ud = raw.get("UserData");
    let img_tags = raw.get("ImageTags");
    let backdrop_tag = raw
        .get("BackdropImageTags")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(Value::as_str)
        .map(ToString::to_string)
        .or_else(|| {
            raw.get("ParentBackdropImageTags")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .and_then(Value::as_str)
                .map(ToString::to_string)
        });

    let genres = raw
        .get("Genres")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();

    let studios = raw
        .get("Studios")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|s| s.get("Name").and_then(Value::as_str))
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();

    let tags = raw
        .get("Tags")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();

    let mut provider_ids = HashMap::new();
    if let Some(obj) = raw.get("ProviderIds").and_then(Value::as_object) {
        for (k, val) in obj {
            if let Some(s) = val.as_str() {
                provider_ids.insert(k.clone(), s.to_string());
            }
        }
    }

    let people = raw
        .get("People")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|p| PersonCredit {
                    id: str_field(p, "Id"),
                    name: str_field(p, "Name"),
                    role: opt_str_field(p, "Role"),
                    kind: str_field(p, "Type"),
                })
                .filter(|p| !p.name.is_empty())
                .collect()
        })
        .unwrap_or_default();

    let first_source = raw
        .get("MediaSources")
        .and_then(Value::as_array)
        .and_then(|a| a.first());

    let streams = first_source
        .and_then(|s| s.get("MediaStreams"))
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
        .or_else(|| raw.get("MediaStreams").and_then(Value::as_array))
        .map(|a| a.iter().filter_map(parse_stream).collect())
        .unwrap_or_default();

    let chapters: Vec<Chapter> = raw
        .get("Chapters")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|c| Chapter {
                    start_secs: c
                        .get("StartPositionTicks")
                        .and_then(Value::as_i64)
                        .map(ticks_to_secs)
                        .unwrap_or(0.0),
                    name: str_field(c, "Name"),
                })
                .collect()
        })
        .unwrap_or_default();

    let runtime_secs = raw
        .get("RunTimeTicks")
        .and_then(Value::as_i64)
        .map(ticks_to_secs)
        .unwrap_or(0.0);

    let media_source_id = first_source.and_then(|s| opt_str_field(s, "Id"));
    let trickplay = parse_trickplay(raw, media_source_id.as_deref());

    let mut item = MediaItem {
        id: str_field(raw, "Id"),
        name: str_field(raw, "Name"),
        original_title: opt_str_field(raw, "OriginalTitle"),
        original_language: opt_str_field(raw, "OriginalLanguage"),
        media_source_id,
        default_audio_index: first_source.and_then(|s| opt_i32_field(s, "DefaultAudioStreamIndex")),
        default_subtitle_index: first_source
            .and_then(|s| opt_i32_field(s, "DefaultSubtitleStreamIndex")),
        item_type: str_field(raw, "Type"),
        library_id: library.map(|l| l.id.clone()),
        library_name: library.map(|l| l.name.clone()),
        is_youtube: library.is_some_and(|l| l.is_youtube),
        series_id: opt_str_field(raw, "SeriesId"),
        series_name: opt_str_field(raw, "SeriesName"),
        season_id: opt_str_field(raw, "SeasonId"),
        season_number: raw
            .get("ParentIndexNumber")
            .and_then(Value::as_i64)
            .map(|n| n as i32),
        episode_number: raw
            .get("IndexNumber")
            .and_then(Value::as_i64)
            .map(|n| n as i32),
        production_year: raw
            .get("ProductionYear")
            .and_then(Value::as_i64)
            .map(|n| n as i32),
        premiere_date: opt_str_field(raw, "PremiereDate"),
        date_created: opt_str_field(raw, "DateCreated"),
        overview: opt_str_field(raw, "Overview"),
        community_rating: raw
            .get("CommunityRating")
            .and_then(Value::as_f64)
            .map(|f| f as f32),
        official_rating: opt_str_field(raw, "OfficialRating"),
        runtime_secs,
        position_secs: ud
            .and_then(|u| u.get("PlaybackPositionTicks"))
            .and_then(Value::as_i64)
            .map(ticks_to_secs)
            .unwrap_or(0.0),
        played: ud
            .and_then(|u| u.get("Played"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
        play_count: ud
            .and_then(|u| u.get("PlayCount"))
            .and_then(Value::as_i64)
            .unwrap_or(0) as i32,
        is_favorite: ud
            .and_then(|u| u.get("IsFavorite"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
        last_played_date: ud.and_then(|u| opt_str_field(u, "LastPlayedDate")),
        container: opt_str_field(raw, "Container"),
        path: opt_str_field(raw, "Path"),
        primary_image_tag: img_tags.and_then(|t| opt_str_field(t, "Primary")),
        backdrop_image_tag: backdrop_tag,
        thumb_image_tag: img_tags.and_then(|t| opt_str_field(t, "Thumb")),
        series_primary_image_tag: opt_str_field(raw, "SeriesPrimaryImageTag"),
        genres,
        studios,
        tags,
        provider_ids,
        people,
        streams,
        chapters,
        segments: Vec::new(),
        trickplay,
        child_count: raw
            .get("ChildCount")
            .and_then(Value::as_i64)
            .map(|n| n as i32),
        unwatched_count: ud
            .and_then(|u| u.get("UnplayedItemCount"))
            .and_then(Value::as_i64)
            .map(|n| n as i32),
        offline_path: None,
        offline_status: None,
    };
    item.segments = crate::segments::infer_segments(&item);
    item
}

fn parse_trickplay(raw: &Value, preferred_source: Option<&str>) -> Option<crate::TrickplayInfo> {
    let sources = raw.get("Trickplay")?.as_object()?;
    let mut best: Option<((u32, bool, u32), crate::TrickplayInfo)> = None;
    for (source_id, widths) in sources {
        if source_id.is_empty() {
            continue;
        }
        let Some(widths) = widths.as_object() else {
            continue;
        };
        let source_match = preferred_source.is_some_and(|id| id == source_id);
        for (width_key, meta) in widths {
            let Some(info) = parse_trickplay_entry(source_id, width_key, meta) else {
                continue;
            };
            let rank = (info.width.abs_diff(320), !source_match, info.width);
            if best.as_ref().is_none_or(|(current, _)| rank < *current) {
                best = Some((rank, info));
            }
        }
    }
    best.map(|(_, info)| info)
}

fn parse_trickplay_entry(
    source_id: &str,
    width_key: &str,
    meta: &Value,
) -> Option<crate::TrickplayInfo> {
    let key_width: u32 = width_key.parse().ok()?;
    let width = trickplay_u32(meta, "Width")?;
    let height = trickplay_u32(meta, "Height")?;
    let tile_width = trickplay_u32(meta, "TileWidth")?;
    let tile_height = trickplay_u32(meta, "TileHeight")?;
    let thumbnail_count = trickplay_u32(meta, "ThumbnailCount")?;
    let interval_ms = trickplay_u32(meta, "Interval")?;
    if width == 0 || width != key_width || height == 0 || tile_width == 0 || tile_height == 0 {
        return None;
    }
    if thumbnail_count == 0 || interval_ms == 0 {
        return None;
    }
    Some(crate::TrickplayInfo {
        width,
        height,
        tile_width,
        tile_height,
        thumbnail_count,
        interval_ms,
        media_source_id: source_id.to_string(),
    })
}

fn trickplay_u32(meta: &Value, key: &str) -> Option<u32> {
    u32::try_from(meta.get(key)?.as_u64()?).ok()
}

/// Compatibility wrapper for callers that only have chapter data.
pub fn derive_chapter_segments(chapters: &[Chapter], runtime_secs: f64) -> Vec<MediaSegment> {
    let item = MediaItem {
        chapters: chapters.to_vec(),
        runtime_secs,
        ..MediaItem::default()
    };
    crate::segments::infer_segments(&item)
}

fn hostname_slug() -> String {
    std::fs::read_to_string("/etc/hostname")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "linux".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::task::JoinHandle;

    const TOKEN: &str = "fixture-token-123";

    /// Answers one loopback request and hands back its raw text.
    async fn stub(status: &str, body: &str) -> (JellyfinClient, JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/jf/", listener.local_addr().unwrap());
        let reply = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let task = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut raw = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                let n = sock.read(&mut buf).await.unwrap();
                raw.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&raw).to_string();
                let done = text.split_once("\r\n\r\n").is_some_and(|(head, body)| {
                    let want = head
                        .lines()
                        .filter_map(|l| l.split_once(':'))
                        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                        .and_then(|(_, v)| v.trim().parse().ok())
                        .unwrap_or(0usize);
                    body.len() >= want
                });
                if done || n == 0 {
                    sock.write_all(reply.as_bytes()).await.unwrap();
                    return text;
                }
            }
        });
        (JellyfinClient::new(base, TOKEN).unwrap(), task)
    }

    fn client() -> JellyfinClient {
        JellyfinClient::new("http://jf.test/base/", TOKEN).unwrap()
    }

    fn assert_authenticated(request: &str, route: &str) {
        assert_eq!(request.lines().next().unwrap(), format!("{route} HTTP/1.1"));
        assert!(request.lines().any(|line| {
            line.to_ascii_lowercase()
                .starts_with("authorization: mediabrowser ")
                && line.contains(&format!("Token=\"{TOKEN}\""))
        }));
    }

    #[tokio::test]
    async fn favorites_and_tiles_use_header_auth_and_hide_upstream_errors() {
        for (favorite, method) in [(true, "POST"), (false, "DELETE")] {
            let (jf, request) = stub("204 No Content", "").await;
            jf.set_favorite("u", "episode", favorite).await.unwrap();
            assert_authenticated(
                &request.await.unwrap(),
                &format!("{method} /jf/Users/u/FavoriteItems/episode"),
            );
        }

        let (jf, request) = stub("200 OK", "tile bytes").await;
        let bytes = jf
            .fetch_trickplay_tile("episode", "source", 320, 2)
            .await
            .unwrap();
        assert_eq!(bytes, b"tile bytes");
        assert_authenticated(
            &request.await.unwrap(),
            "GET /jf/Videos/episode/Trickplay/320/2.jpg?mediaSourceId=source",
        );

        for tile in [true, false] {
            let (jf, request) = stub("403 Forbidden", "private upstream error").await;
            let error = if tile {
                jf.fetch_trickplay_tile("episode", TOKEN, 320, 2)
                    .await
                    .unwrap_err()
            } else {
                jf.set_favorite("u", TOKEN, true).await.unwrap_err()
            };
            request.await.unwrap();
            let message = format!("{error:#}");
            assert!(message.contains("403"));
            assert!(!message.contains(TOKEN));
            assert!(!message.contains("private upstream error"));
        }
    }

    fn json_body(request: &str) -> Value {
        serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap()
    }

    fn source_fixture() -> Value {
        json!({
            "Id": "source1", "Name": "1080p", "Container": "mkv", "ETag": "rev1",
            "DefaultAudioStreamIndex": 2, "DefaultSubtitleStreamIndex": -1,
            "MediaStreams": [
                { "Index": 0, "Type": "Subtitle", "Codec": "subrip", "IsExternal": true,
                  "DeliveryUrl": "/x?api_key=leak" },
                { "Index": 2, "Type": "Audio", "Codec": "flac", "Language": "jpn" }
            ]
        })
    }

    #[test]
    fn session_distinguishes_unknown_muted_and_off() {
        let unknown = parse_session(&json!({"TranscodingInfo": null}));
        assert!(!unknown.is_transcoding);
        assert_eq!(unknown.is_muted, None);
        assert_eq!(unknown.supported_commands, None);
        let tv = parse_session(&json!({"SupportedCommands":["SetVolume"], "PlayState": {
            "IsMuted":false,"VolumeLevel":0,"AudioStreamIndex":2,"SubtitleStreamIndex":-1
        }}));
        assert_eq!(tv.is_muted, Some(false));
        assert_eq!(tv.volume_level, Some(0));
        assert_eq!(tv.audio_stream_index, Some(2));
        assert_eq!(tv.subtitle_stream_index, Some(-1));
        assert_eq!(tv.supported_commands.unwrap(), ["SetVolume"]);
    }

    #[test]
    fn item_keeps_first_source_defaults_and_language() {
        let item = parse_item(&json!({
            "Id": "item1", "OriginalLanguage": "ja",
            "MediaStreams": [{"Index": 9, "Type": "Audio"}],
            "MediaSources": [source_fixture(), { "Id": "source2", "DefaultAudioStreamIndex": 9 }]
        }));
        assert_eq!(item.original_language.as_deref(), Some("ja"));
        assert_eq!(item.media_source_id.as_deref(), Some("source1"));
        assert_eq!(item.default_audio_index, Some(2));
        assert_eq!(item.default_subtitle_index, Some(-1));
        assert_eq!(item.streams.len(), 2);
        assert!(item.streams[0].is_external);
        assert!(item.streams[0].delivery_url.is_none());
    }

    #[test]
    fn item_without_sources_has_no_defaults() {
        for raw in [
            json!({ "Id": "s" }),
            json!({ "Id": "s", "MediaSources": [] }),
            json!({ "Id": "s", "OriginalLanguage": "", "MediaSources": [{
                "DefaultAudioStreamIndex": null, "DefaultSubtitleStreamIndex": 4294967296i64 }] }),
        ] {
            let item = parse_item(&raw);
            assert!(item.original_language.is_none());
            assert!(item.media_source_id.is_none());
            assert!(item.default_audio_index.is_none());
            assert!(item.default_subtitle_index.is_none());
        }
    }

    fn trickplay_meta(width: u32, height: u32, count: u32, interval: u32) -> Value {
        json!({
            "Width": width, "Height": height, "TileWidth": 10, "TileHeight": 10,
            "ThumbnailCount": count, "Interval": interval
        })
    }

    #[test]
    fn item_picks_trickplay_width_near_320_for_its_source() {
        let raw = json!({
            "Id": "item1",
            "MediaSources": [{"Id": "source1"}],
            "Trickplay": {
                "source2": {
                    "320": trickplay_meta(320, 180, 100, 10_000)
                },
                "source1": {
                    "160": trickplay_meta(160, 90, 50, 10_000),
                    "384": trickplay_meta(384, 216, 100, 10_000),
                    "640": trickplay_meta(640, 360, 100, 10_000)
                }
            }
        });
        let item = parse_item(&raw);
        let tp = item.trickplay.unwrap();
        // Width closeness wins: the exact 320 in source2 beats source1's 384.
        assert_eq!(tp.media_source_id, "source2");
        assert_eq!(tp.width, 320);
        assert_eq!(tp.height, 180);
        assert_eq!(tp.tile_width, 10);
        assert_eq!(tp.tile_height, 10);
        assert_eq!(tp.thumbnail_count, 100);
        assert_eq!(tp.interval_ms, 10_000);

        let both = json!({
            "Id": "item1",
            "MediaSources": [{"Id": "source1"}],
            "Trickplay": {
                "source2": { "320": trickplay_meta(320, 180, 100, 10_000) },
                "source1": { "320": trickplay_meta(320, 180, 200, 5_000) }
            }
        });
        let tp = parse_item(&both).trickplay.unwrap();
        assert_eq!(tp.media_source_id, "source1");
        assert_eq!(tp.thumbnail_count, 200);
        assert_eq!(tp.interval_ms, 5_000);
    }

    #[test]
    fn item_skips_malformed_trickplay_entries() {
        let raw = json!({
            "Id": "item1",
            "MediaSources": [{"Id": "source1"}],
            "Trickplay": {
                "source1": {
                    "320": {"Width": 320, "Height": 180, "TileWidth": 10, "TileHeight": 10,
                            "ThumbnailCount": 0, "Interval": 10_000},
                    "not-a-width": trickplay_meta(320, 180, 10, 10_000),
                    "481": trickplay_meta(320, 180, 10, 10_000),
                    "480": {"Width": 480, "Height": "270", "TileWidth": 10, "TileHeight": 10,
                            "ThumbnailCount": 10, "Interval": 10_000},
                    "640": trickplay_meta(640, 360, 10, 10_000)
                }
            }
        });
        let tp = parse_item(&raw).trickplay.unwrap();
        assert_eq!(tp.width, 640);
        for raw in [
            json!({"Id": "item1", "Trickplay": null}),
            json!({"Id": "item1", "Trickplay": {"source1": []}}),
            json!({"Id": "item1", "Trickplay": {"source1": {"320": {"Width": 320}}}}),
        ] {
            assert!(parse_item(&raw).trickplay.is_none());
        }
    }

    #[test]
    fn item_infers_segments_from_chapters() {
        let raw = json!({
            "Id": "item1",
            "RunTimeTicks": 1400i64 * 10_000_000,
            "Chapters": [
                {"Name": "Opening", "StartPositionTicks": 10i64 * 10_000_000},
                {"Name": "Part A", "StartPositionTicks": 100i64 * 10_000_000},
                {"Name": "Ending", "StartPositionTicks": 1300i64 * 10_000_000}
            ]
        });
        let item = parse_item(&raw);
        assert!(
            item.segments.iter().any(|s| s.kind == "Intro"),
            "{:?}",
            item.segments
        );
        assert!(
            item.segments.iter().any(|s| s.kind == "Outro"),
            "{:?}",
            item.segments
        );
        let wrapper = derive_chapter_segments(&item.chapters, item.runtime_secs);
        assert_eq!(wrapper.len(), item.segments.len());
    }

    #[test]
    fn subtitle_url_maps_codecs_and_carries_no_token() {
        let jf = client();
        for (codec, ext) in [
            ("ass", "ass"),
            ("SSA", "ass"),
            ("subrip", "srt"),
            ("srt", "srt"),
            ("webvtt", "vtt"),
            ("vtt", "vtt"),
        ] {
            assert_eq!(
                jf.external_subtitle_url("item1", "source1", 3, codec)
                    .unwrap(),
                format!("http://jf.test/base/Videos/item1/source1/Subtitles/3/0/Stream.{ext}")
            );
        }
    }

    #[test]
    fn subtitle_url_rejects_unsafe_input() {
        let jf = client();
        for bad in ["", "..", "a/b", "a?b", "a%2Fb", "http://evil"] {
            assert!(jf.external_subtitle_url(bad, "s", 0, "srt").is_err());
            assert!(jf.external_subtitle_url("i", bad, 0, "srt").is_err());
        }
        assert!(jf.external_subtitle_url("i", "s", -1, "srt").is_err());
        for codec in ["", "pgssub", "srt/../x"] {
            assert!(jf.external_subtitle_url("i", "s", 0, codec).is_err());
        }
    }

    #[test]
    fn direct_stream_url_still_works_without_headers() {
        assert_eq!(
            client().direct_stream_url("item1", Some("mkv,webm")),
            format!(
                "http://jf.test/base/Videos/item1/stream.mkv?static=true&MediaSourceId=item1&api_key={TOKEN}"
            )
        );
    }

    #[tokio::test]
    async fn sidecar_discovery_does_not_replace_metadata() {
        let (jf, request) = stub("204 No Content", "").await;
        jf.refresh_item_streams("id").await.unwrap();
        assert!(request.await.unwrap().starts_with("POST /jf/Items/id/Refresh?MetadataRefreshMode=Default&ImageRefreshMode=None&ReplaceAllMetadata=false HTTP/"));
    }

    #[tokio::test]
    async fn cast_preserves_explicit_off_and_initial_position() {
        let (jf, request) = stub("204 No Content", "").await;
        jf.cast_play_items_with_tracks("tv", &["id".into()], Some(1.5), Some(2), Some(-1))
            .await
            .unwrap();
        assert!(request.await.unwrap().contains(
            "&startPositionTicks=15000000&audioStreamIndex=2&subtitleStreamIndex=-1 HTTP/"
        ));
    }

    #[tokio::test]
    async fn direct_play_uses_selected_source_and_header_auth() {
        let (jf, request) = stub("200 OK", "").await;
        jf.stream_request("item1", "version2", Some("mp4"), true)
            .unwrap()
            .send()
            .await
            .unwrap();
        let raw = request.await.unwrap();
        assert!(raw.starts_with(
            "HEAD /jf/Videos/item1/stream.mp4?static=true&MediaSourceId=version2 HTTP/"
        ));
        assert!(raw.contains(&format!("Token=\"{TOKEN}\"")));
        assert!(raw.contains("accept-encoding: identity"));
        assert!(!raw.contains("api_key="));
    }

    #[tokio::test]
    async fn admin_logs_redact_before_tailing() {
        let (jf, request) = stub("200 OK", &format!("first\n{TOKEN} /stream?api_key=other")).await;
        assert_eq!(
            jf.admin_read_log("server", 1).await.unwrap(),
            "REDACTED /stream?api_key=REDACTED"
        );
        request.await.unwrap();
    }

    #[test]
    fn authorization_header_is_marked_sensitive() {
        let header = client().authorization_header();
        assert!(header.is_sensitive());
        assert!(!format!("{header:?}").contains(TOKEN));
        let value = header.to_str().unwrap();
        assert!(value.starts_with("MediaBrowser "));
        assert!(value.contains(&format!("Token=\"{TOKEN}\"")));
    }

    #[tokio::test]
    async fn playback_info_returns_every_source() {
        let body = json!({
            "PlaySessionId": "play1",
            "MediaSources": [source_fixture(), { "Id": "source2", "DefaultAudioStreamIndex": 1 }]
        });
        let (jf, request) = stub("200 OK", &body.to_string()).await;
        let info = jf.fetch_playback_info("user1", "item1").await.unwrap();
        let request = request.await.unwrap();
        assert!(request.starts_with("GET /jf/Items/item1/PlaybackInfo?userId=user1 HTTP/1.1"));
        assert!(request.contains(&format!("Token=\"{TOKEN}\"")));
        assert_eq!(info.play_session_id.as_deref(), Some("play1"));
        assert_eq!(info.media_sources.len(), 2);
        let first = &info.media_sources[0];
        assert_eq!(first.default_audio_index, Some(2));
        assert_eq!(first.default_subtitle_index, Some(-1));
        assert_eq!(first.etag.as_deref(), Some("rev1"));
        assert_eq!(first.streams.len(), 2);
        assert_eq!(info.media_sources[1].default_audio_index, Some(1));
        assert_eq!(info.media_sources[1].default_subtitle_index, None);
    }

    #[test]
    fn playback_info_distinguishes_malformed_from_empty() {
        assert!(parse_playback_info(&json!({})).is_err());
        let empty = json!({ "MediaSources": [], "ErrorCode": "NoCompatibleStream" });
        let info = parse_playback_info(&empty).unwrap();
        assert!(info.media_sources.is_empty());
        assert_eq!(info.error_code.as_deref(), Some("NoCompatibleStream"));
    }

    #[tokio::test]
    async fn password_reset_sends_only_the_new_password() {
        let (jf, request) = stub("204 No Content", "").await;
        jf.admin_reset_user_password("user1", " pass word ")
            .await
            .unwrap();
        let request = request.await.unwrap();
        assert!(request.starts_with("POST /jf/Users/Password?userId=user1 HTTP/1.1"));
        assert_eq!(json_body(&request), json!({ "NewPw": " pass word " }));
    }

    #[tokio::test]
    async fn password_reset_validates_and_hides_the_password() {
        assert!(client().admin_reset_user_password("", "x").await.is_err());
        assert!(client().admin_reset_user_password("u", " ").await.is_err());
        let (jf, request) = stub("403 Forbidden", "rejected hunter2").await;
        let err = jf
            .admin_reset_user_password("user1", "hunter2")
            .await
            .unwrap_err();
        request.await.unwrap();
        let err = format!("{err:?}");
        assert!(err.contains("403") && !err.contains("hunter2"), "{err}");
    }

    #[tokio::test]
    async fn cast_commands_match_the_wire_contract() {
        let (jf, request) = stub("204 No Content", "").await;
        jf.cast_stop("sess1").await.unwrap();
        let request = request.await.unwrap();
        assert!(request.starts_with("POST /jf/Sessions/sess1/Playing/Stop HTTP/1.1"));

        let (jf, request) = stub("204 No Content", "").await;
        jf.cast_set_volume("sess1", 40).await.unwrap();
        let request = request.await.unwrap();
        assert!(request.starts_with("POST /jf/Sessions/sess1/Command HTTP/1.1"));
        assert_eq!(
            json_body(&request),
            json!({ "Name": "SetVolume", "Arguments": { "Volume": "40" } })
        );

        assert!(client().cast_set_volume("sess1", 101).await.is_err());
        assert!(client().cast_stop("").await.is_err());
    }

    #[tokio::test]
    async fn errors_never_contain_tokens() {
        // Long enough that truncating before redacting would leave half a token.
        let body = format!("{}{TOKEN} /x?api_key=other-secret", "x".repeat(230));
        let (jf, request) = stub("500 Internal Server Error", &body).await;
        let err = format!("{:?}", jf.server_info().await.unwrap_err());
        request.await.unwrap();
        assert!(err.contains("500") && !err.contains("fixture"), "{err}");

        let (jf, request) = stub("500 Internal Server Error", "?api_key=other-secret").await;
        let err = format!("{:?}", jf.server_info().await.unwrap_err());
        request.await.unwrap();
        assert!(!err.contains("other-secret"), "{err}");

        let (jf, request) = stub("404 Not Found", "no key victim-key").await;
        let err = format!(
            "{:?}",
            jf.admin_revoke_api_key("victim-key").await.unwrap_err()
        );
        request.await.unwrap();
        assert!(err.contains("404") && !err.contains("victim-key"), "{err}");
    }

    #[tokio::test]
    async fn transport_errors_omit_the_url() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let jf = JellyfinClient::new(format!("http://me:urlpass@127.0.0.1:{port}"), TOKEN).unwrap();
        for err in [
            jf.server_info().await.unwrap_err(),
            jf.admin_read_log("a", 0).await.unwrap_err(),
            jf.download_image_bytes("i", "Primary", 10, None, None)
                .await
                .unwrap_err(),
        ] {
            assert!(!format!("{err:?}").contains("urlpass"));
        }
    }
}
