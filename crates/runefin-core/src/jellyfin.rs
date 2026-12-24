use std::collections::HashMap;
use std::time::Duration;

use anyhow::{Context, Result};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue};
use serde_json::{Value, json};

use crate::models::{
    ApiKeyInfo, Chapter, JellyfinUser, LibraryView, MediaItem, MediaSegment, MediaStream,
    PersonCredit, PluginInfo, RemoteSearchResult, RemoteSession, ScheduledTask, ServerInfo,
    ServerLogFile, SyncPlayGroup, VirtualFolder, secs_to_ticks, ticks_to_secs,
};

#[derive(Clone)]
pub struct JellyfinClient {
    base_url: String,
    api_key: String,
    device_id: String,
    http: reqwest::Client,
}

impl JellyfinClient {
    pub fn new(base_url: impl Into<String>, api_key: impl Into<String>) -> Result<Self> {
        let base_url = base_url.into().trim_end_matches('/').to_string();
        let api_key = api_key.into().trim().to_string();
        let device_id = format!("runefin-{}", hostname_slug());
        let auth_val = format!(
            "MediaBrowser Client=\"Runefin\", Device=\"{device_id}\", DeviceId=\"{device_id}\", Version=\"0.1.0\", Token=\"{api_key}\""
        );
        let mut headers = HeaderMap::new();
        headers.insert(
            AUTHORIZATION,
            HeaderValue::from_str(&auth_val).context("invalid auth header")?,
        );
        let http = reqwest::Client::builder()
            .default_headers(headers)
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(45))
            .pool_max_idle_per_host(8)
            .build()
            .context("build reqwest client")?;

        Ok(Self {
            base_url,
            api_key,
            device_id,
            http,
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

    pub fn direct_stream_url(&self, item_id: &str, container: Option<&str>) -> String {
        let ext = container
            .and_then(|c| c.split(',').next())
            .map(str::trim)
            .filter(|s| {
                !s.is_empty() && s.len() <= 5 && s.chars().all(|ch| ch.is_ascii_alphanumeric())
            })
            .unwrap_or("mkv");
        format!(
            "{}/Videos/{}/stream.{}?static=true&MediaSourceId={}&api_key={}",
            self.base_url,
            urlencoding::encode(item_id),
            ext,
            urlencoding::encode(item_id),
            urlencoding::encode(&self.api_key),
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
        let resp = self.http.get(&url).send().await?.error_for_status()?;
        Ok(resp.bytes().await?.to_vec())
    }

    async fn get_json(&self, path: &str) -> Result<Value> {
        let url = format!("{}{}", self.base_url, path);
        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .with_context(|| format!("GET {path}"))?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            anyhow::bail!(
                "GET {path} failed ({status}): {}",
                body.chars().take(240).collect::<String>()
            );
        }
        resp.json()
            .await
            .with_context(|| format!("decode JSON from {path}"))
    }

    async fn post_json(&self, path: &str, body: Option<Value>) -> Result<Value> {
        let url = format!("{}{}", self.base_url, path);
        let mut req = self.http.post(&url);
        if let Some(b) = body {
            req = req.header(CONTENT_TYPE, "application/json").json(&b);
        }
        let resp = req.send().await.with_context(|| format!("POST {path}"))?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            anyhow::bail!(
                "POST {path} failed ({status}): {}",
                text.chars().take(240).collect::<String>()
            );
        }
        let text = resp.text().await.unwrap_or_default();
        if text.trim().is_empty() {
            Ok(Value::Null)
        } else {
            Ok(serde_json::from_str(&text).unwrap_or(Value::String(text)))
        }
    }

    async fn delete_req(&self, path: &str) -> Result<()> {
        let url = format!("{}{}", self.base_url, path);
        let resp = self
            .http
            .delete(&url)
            .send()
            .await
            .with_context(|| format!("DELETE {path}"))?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            anyhow::bail!(
                "DELETE {path} failed ({status}): {}",
                text.chars().take(240).collect::<String>()
            );
        }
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
        let fields = "Overview,Genres,Studios,People,Tags,ProviderIds,Path,DateCreated,PremiereDate,MediaStreams,MediaSources,Chapters,ChildCount,OriginalTitle,OfficialRating,CommunityRating";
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
                let mut item = parse_item(raw);
                item.library_id = Some(library.id.clone());
                item.library_name = Some(library.name.clone());
                item.is_youtube = library.is_youtube;
                out.push(item);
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
        let ids = item_ids.join(",");
        let mut path = format!(
            "/Sessions/{}/Playing?playCommand=PlayNow&itemIds={}",
            urlencoding::encode(session_id),
            urlencoding::encode(&ids)
        );
        if let Some(s) = start_secs {
            path.push_str(&format!("&startPositionTicks={}", secs_to_ticks(s)));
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
        self.delete_req(&format!("/Auth/Keys/{}", urlencoding::encode(key)))
            .await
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
        let resp = self.http.get(&url).send().await?.error_for_status()?;
        let text = resp.text().await?;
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
    let ti = s.get("TranscodingInfo");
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
        last_activity: str_field(s, "LastActivityDate"),
    }
}

pub fn parse_item(raw: &Value) -> MediaItem {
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

    let streams = raw
        .get("MediaStreams")
        .and_then(Value::as_array)
        .or_else(|| {
            raw.get("MediaSources")
                .and_then(Value::as_array)
                .and_then(|ms| ms.first())
                .and_then(|s| s.get("MediaStreams"))
                .and_then(Value::as_array)
        })
        .map(|a| {
            a.iter()
                .map(|s| MediaStream {
                    index: s.get("Index").and_then(Value::as_i64).unwrap_or(0) as i32,
                    stream_type: str_field(s, "Type"),
                    codec: str_field(s, "Codec"),
                    language: opt_str_field(s, "Language"),
                    title: opt_str_field(s, "Title"),
                    display_title: opt_str_field(s, "DisplayTitle")
                        .or_else(|| opt_str_field(s, "Title"))
                        .unwrap_or_else(|| str_field(s, "Codec")),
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
                    delivery_url: opt_str_field(s, "DeliveryUrl"),
                })
                .collect()
        })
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

    // Derive OP/ED skip segments automatically from MKV chapters if named clearly (e.g. "OP", "Opening", "ED", "Ending", "Credits").
    let segments = derive_chapter_segments(&chapters, runtime_secs);

    MediaItem {
        id: str_field(raw, "Id"),
        name: str_field(raw, "Name"),
        original_title: opt_str_field(raw, "OriginalTitle"),
        item_type: str_field(raw, "Type"),
        library_id: None,
        library_name: None,
        is_youtube: false,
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
        segments,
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
    }
}

pub fn derive_chapter_segments(chapters: &[Chapter], runtime_secs: f64) -> Vec<MediaSegment> {
    let mut out = Vec::new();
    for (idx, ch) in chapters.iter().enumerate() {
        let lower = ch.name.trim().to_ascii_lowercase();
        let kind = if lower == "op"
            || lower == "opening"
            || lower == "intro"
            || lower.starts_with("opening ")
            || lower.starts_with("op ")
        {
            Some("Intro")
        } else if lower == "ed"
            || lower == "ending"
            || lower == "outro"
            || lower == "credits"
            || lower.starts_with("ending ")
            || lower.starts_with("end credits")
        {
            Some("Outro")
        } else if lower == "recap" || lower == "previously on" {
            Some("Recap")
        } else if lower == "preview" || lower == "next episode" {
            Some("Preview")
        } else {
            None
        };
        if let Some(kind) = kind {
            let end_secs = chapters
                .get(idx + 1)
                .map(|next| next.start_secs)
                .unwrap_or(runtime_secs);
            if end_secs > ch.start_secs + 5.0 && (end_secs - ch.start_secs) <= 240.0 {
                out.push(MediaSegment {
                    id: format!("chapter-{idx}"),
                    kind: kind.into(),
                    start_secs: ch.start_secs,
                    end_secs,
                    source: "chapter".into(),
                });
            }
        }
    }
    out
}

fn hostname_slug() -> String {
    std::fs::read_to_string("/etc/hostname")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "linux".into())
}
