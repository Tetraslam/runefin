//! Seerr (Jellyseerr/Overseerr) client: endpoint orchestration, profile selection,
//! season eligibility and account-bound request mutations.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio::time::timeout;

use crate::models::{
    SeerrCreateRequest, SeerrDetail, SeerrDiscoverPayload, SeerrProfileOption, SeerrRequestItem,
    SeerrRequestSummary, SeerrSearchResult,
};

type R<T> = Result<T, SeerrError>;

mod auth;
mod parse;
pub use auth::{SeerrClient, SeerrError};
use parse::*;
#[cfg(test)]
mod tests;

const ACTIVE_REQUEST_STATUSES: [i32; 2] = [1, 2];
const KNOWN_REQUEST_STATUSES: [i32; 5] = [1, 2, 3, 4, 5];
const MAX_SEARCH_QUERY_CHARS: usize = 256;
const MAX_SEARCH_PAGE: u32 = 500;
const MAX_SERVICE_SERVERS: usize = 32;
pub const MAX_REQUEST_TAKE: u32 = 200;

fn is_auth_failure(error: SeerrError) -> bool {
    matches!(error, SeerrError::Unauthorized | SeerrError::Forbidden)
}

fn pick_error(errors: Vec<SeerrError>) -> SeerrError {
    errors
        .iter()
        .copied()
        .find(|error| is_auth_failure(*error))
        .or_else(|| errors.first().copied())
        .unwrap_or(SeerrError::InvalidResponse)
}

fn require_kind(media_type: &str) -> R<&'static str> {
    match media_type {
        "movie" => Ok("movie"),
        "tv" => Ok("tv"),
        _ => Err(SeerrError::InvalidInput),
    }
}

fn require_tmdb_id(tmdb_id: i64) -> R<()> {
    if tmdb_id > 0 {
        Ok(())
    } else {
        Err(SeerrError::InvalidInput)
    }
}

fn provisional_title(media_type: &str, tmdb_id: i64) -> String {
    let prefix = if media_type == "movie" { "Movie" } else { "TV" };
    format!("{prefix} #{tmdb_id}")
}

impl SeerrClient {
    pub async fn search(&self, query: &str, page: u32) -> R<Vec<SeerrSearchResult>> {
        let query = query.trim();
        if query.is_empty() {
            return Ok(Vec::new());
        }
        if query.chars().count() > MAX_SEARCH_QUERY_CHARS || page == 0 || page > MAX_SEARCH_PAGE {
            return Err(SeerrError::InvalidInput);
        }
        let page = page.to_string();
        let value = self
            .get("/search", &[("query", query), ("page", &page)])
            .await?;
        cards(&value, None)
    }

    pub async fn discover_home(&self) -> R<SeerrDiscoverPayload> {
        const SHELVES: [(&str, Option<&str>); 5] = [
            ("/discover/trending", None),
            ("/discover/movies", Some("movie")),
            ("/discover/tv", Some("tv")),
            ("/discover/movies/upcoming", Some("movie")),
            ("/discover/tv/upcoming", Some("tv")),
        ];
        let semaphore = Arc::new(Semaphore::new(4));
        let mut tasks = JoinSet::new();
        for (index, (path, fallback)) in SHELVES.into_iter().enumerate() {
            let client = self.clone();
            let semaphore = semaphore.clone();
            tasks.spawn(async move {
                let permit = semaphore.acquire_owned().await;
                let result = match permit {
                    Ok(_permit) => client.shelf(path, fallback).await,
                    Err(_) => Err(SeerrError::Transport),
                };
                (index, result)
            });
        }
        let mut results: Vec<Option<R<Vec<SeerrSearchResult>>>> =
            (0..SHELVES.len()).map(|_| None).collect();
        while let Some(joined) = tasks.join_next().await {
            if let Ok((index, result)) = joined {
                results[index] = Some(result);
            }
        }
        let mut shelves: [Vec<SeerrSearchResult>; 5] = std::array::from_fn(|_| Vec::new());
        let mut errors = Vec::new();
        for (index, result) in results.into_iter().enumerate() {
            match result.unwrap_or(Err(SeerrError::InvalidResponse)) {
                Ok(items) => shelves[index] = items,
                Err(error) => errors.push(error),
            }
        }
        if errors.len() == SHELVES.len() || errors.iter().any(|e| is_auth_failure(*e)) {
            return Err(pick_error(errors));
        }
        let mut status = self.status().await;
        if let Some(error) = errors.first().copied()
            && status.active
        {
            status.error = Some(error.to_string());
        }
        let [trending, movies, tv, upcoming_movies, upcoming_tv] = shelves;
        Ok(SeerrDiscoverPayload {
            status,
            trending,
            movies,
            tv,
            upcoming_movies,
            upcoming_tv,
        })
    }

    async fn shelf(&self, path: &str, fallback: Option<&str>) -> R<Vec<SeerrSearchResult>> {
        let value = self.get(path, &[("page", "1")]).await?;
        cards(&value, fallback)
    }

    pub async fn detail(&self, media_type: &str, tmdb_id: i64) -> R<SeerrDetail> {
        let kind = require_kind(media_type)?;
        require_tmdb_id(tmdb_id)?;
        let base_path = format!("/{kind}/{tmdb_id}");
        let similar_path = format!("/{kind}/{tmdb_id}/similar");
        let (main, similar) = tokio::join!(
            self.get(&base_path, &[]),
            self.get(&similar_path, &[("page", "1")]),
        );
        let main = main?;
        let mut detail = parse_detail(&main, kind, tmdb_id, self.read_user().await?)?;
        match similar {
            Ok(value) => {
                if let Ok(similar) = cards(&value, Some(kind)) {
                    detail.similar = similar;
                }
            }
            Err(error) if is_auth_failure(error) => return Err(error),
            Err(_) => {}
        }
        Ok(detail)
    }

    async fn fresh_detail(&self, kind: &str, tmdb_id: i64) -> R<SeerrDetail> {
        let value = self.get(&format!("/{kind}/{tmdb_id}"), &[]).await?;
        parse_detail(&value, kind, tmdb_id, self.read_user().await?)
    }

    pub async fn list_requests(&self, filter: &str, take: u32) -> R<Vec<SeerrRequestItem>> {
        if !matches!(
            filter,
            "all" | "pending" | "approved" | "processing" | "available"
        ) {
            return Err(SeerrError::InvalidInput);
        }
        if !(1..=MAX_REQUEST_TAKE).contains(&take) {
            return Err(SeerrError::InvalidInput);
        }
        let user = self.read_user().await?;
        let take = take as usize;
        let page_size = take.min(50);
        let mut rows = Vec::with_capacity(take);
        for (page, skip) in (0..take).step_by(page_size).enumerate() {
            let value = self
                .get(
                    "/request",
                    &[
                        ("take", &page_size.to_string()),
                        ("skip", &skip.to_string()),
                        ("sort", "added"),
                        ("filter", filter),
                    ],
                )
                .await?;
            let results = value["results"]
                .as_array()
                .ok_or(SeerrError::InvalidResponse)?;
            if results.len() > page_size {
                return Err(SeerrError::InvalidResponse);
            }
            for raw in results.iter().take(take - rows.len()) {
                rows.push(parse_request(raw, user)?);
            }
            if results.len() < page_size
                || value["pageInfo"]["pages"]
                    .as_u64()
                    .is_some_and(|pages| pages <= page as u64 + 1)
            {
                break;
            }
        }
        self.enrich_request_rows(&mut rows).await;
        Ok(rows)
    }

    async fn enrich_request_rows(&self, rows: &mut [SeerrRequestItem]) {
        let mut keys = Vec::new();
        let mut seen = HashSet::new();
        for row in rows.iter() {
            let provisional = row.title.is_empty()
                || row.title == provisional_title(&row.media_type, row.tmdb_id);
            if !(provisional || row.year.is_none() || row.poster_path.is_none()) {
                continue;
            }
            let key = (row.media_type.clone(), row.tmdb_id);
            if seen.insert(key.clone()) {
                keys.push(key);
            }
        }
        if keys.is_empty() {
            return;
        }
        let mut tasks = JoinSet::new();
        for (kind, tmdb_id) in keys {
            let client = self.clone();
            tasks.spawn(async move {
                let permit = client.metadata_slots.acquire().await;
                let meta = match permit {
                    Ok(_permit) => client.base_metadata(&kind, tmdb_id).await.ok(),
                    Err(_) => None,
                };
                ((kind, tmdb_id), meta)
            });
        }
        let mut metas: HashMap<(String, i64), BaseMetadata> = HashMap::new();
        // Each GET has its own timeout. A slow first batch must not starve later pages.
        while let Some(joined) = tasks.join_next().await {
            if let Ok((key, Some(meta))) = joined {
                metas.insert(key, meta);
            }
        }
        for row in rows.iter_mut() {
            let Some(meta) = metas.get(&(row.media_type.clone(), row.tmdb_id)) else {
                continue;
            };
            let provisional = row.title.is_empty()
                || row.title == provisional_title(&row.media_type, row.tmdb_id);
            if provisional && !meta.title.is_empty() {
                row.title = meta.title.clone();
            }
            if row.year.is_none() {
                row.year = meta.year.clone();
            }
            if row.poster_path.is_none() {
                row.poster_path = meta.poster_path.clone();
            }
        }
    }

    async fn base_metadata(&self, kind: &str, tmdb_id: i64) -> R<BaseMetadata> {
        let value = self.get(&format!("/{kind}/{tmdb_id}"), &[]).await?;
        let detail = parse_detail(&value, kind, tmdb_id, None)?;
        Ok(BaseMetadata {
            title: detail.title,
            year: detail.year,
            poster_path: detail.poster_path,
        })
    }

    pub async fn list_profiles(&self, media_type: &str) -> R<Vec<SeerrProfileOption>> {
        let view = self.profile_view(media_type).await?;
        Ok(view.entries.into_iter().map(|entry| entry.option).collect())
    }

    async fn profile_view(&self, media_type: &str) -> R<ProfileView> {
        timeout(Duration::from_secs(15), self.fetch_profiles(media_type))
            .await
            .map_err(|_| SeerrError::Timeout)?
    }

    async fn fetch_profiles(&self, media_type: &str) -> R<ProfileView> {
        let service = if require_kind(media_type)? == "movie" {
            "radarr"
        } else {
            "sonarr"
        };
        let list = self.get(&format!("/service/{service}"), &[]).await?;
        let servers = list.as_array().ok_or(SeerrError::InvalidResponse)?;
        if servers.len() > MAX_SERVICE_SERVERS {
            return Err(SeerrError::InvalidResponse);
        }
        let mut bases = Vec::with_capacity(servers.len());
        let mut seen_servers = HashSet::new();
        for item in servers {
            let base = parse_server_settings(object(item)?)?;
            if !seen_servers.insert(base.server_id) {
                return Err(SeerrError::InvalidResponse);
            }
            bases.push(base);
        }
        let mut details: Vec<Option<R<Value>>> = (0..bases.len()).map(|_| None).collect();
        if !bases.is_empty() {
            let semaphore = Arc::new(Semaphore::new(4));
            let mut tasks = JoinSet::new();
            for (index, base) in bases.iter().enumerate() {
                let client = self.clone();
                let semaphore = semaphore.clone();
                let path = format!("/service/{service}/{}", base.server_id);
                tasks.spawn(async move {
                    let permit = semaphore.acquire_owned().await;
                    let result = match permit {
                        Ok(_permit) => client.get(&path, &[]).await,
                        Err(_) => Err(SeerrError::Transport),
                    };
                    (index, result)
                });
            }
            while let Some(joined) = tasks.join_next().await {
                if let Ok((index, result)) = joined {
                    details[index] = Some(result);
                }
            }
        }
        let mut entries = Vec::new();
        let mut seen_pairs = HashSet::new();
        for (index, base) in bases.iter().enumerate() {
            let detail = match details[index].take() {
                Some(result) => result?,
                None => return Err(SeerrError::InvalidResponse),
            };
            let parsed = parse_service_detail(base, &detail)?;
            let is_default_server = parsed.effective.is_default.unwrap_or(false);
            let is_4k = parsed.effective.is_4k.unwrap_or(false);
            let root_folder = parsed.root_folder;
            let mut active_id = parsed.effective.active_profile_id;
            if active_id.is_none()
                && let Some(name) = parsed.effective.active_profile_name.as_deref()
            {
                let matches: Vec<i32> = parsed
                    .profiles
                    .iter()
                    .filter(|(_, profile_name)| profile_name == name)
                    .map(|(id, _)| *id)
                    .collect();
                if matches.len() == 1 {
                    active_id = Some(matches[0]);
                }
            }
            for (profile_id, name) in parsed.profiles {
                let active = active_id == Some(profile_id);
                if !seen_pairs.insert((base.server_id, profile_id)) {
                    return Err(SeerrError::InvalidResponse);
                }
                entries.push(ProfileEntry {
                    option: SeerrProfileOption {
                        server_id: base.server_id,
                        profile_id,
                        name,
                        root_folder: root_folder.clone(),
                        is_default: is_default_server && !is_4k && active,
                        is_4k,
                    },
                    active,
                });
            }
        }
        Ok(ProfileView { entries })
    }

    pub async fn create_request(
        &self,
        req: &SeerrCreateRequest,
        seerr_user_id: i64,
    ) -> R<SeerrRequestSummary> {
        let kind = require_kind(&req.media_type)?;
        require_tmdb_id(req.tmdb_id)?;
        if seerr_user_id <= 0 {
            return Err(SeerrError::InvalidInput);
        }
        if req.server_id.is_some_and(|server| server < 0) {
            return Err(SeerrError::InvalidInput);
        }
        if req.profile_id.is_some_and(|profile| profile <= 0) {
            return Err(SeerrError::InvalidInput);
        }
        let explicit_seasons = match (kind, &req.seasons) {
            ("movie", Some(_)) => return Err(SeerrError::InvalidInput),
            ("movie", None) => None,
            (_, Some(seasons)) => {
                if seasons.is_empty() {
                    return Err(SeerrError::InvalidInput);
                }
                let mut seen = HashSet::new();
                for &season in seasons {
                    if season <= 0 || !seen.insert(season) {
                        return Err(SeerrError::InvalidInput);
                    }
                }
                let mut sorted = seasons.clone();
                sorted.sort_unstable();
                Some(sorted)
            }
            (_, None) => None,
        };
        if req
            .root_folder
            .as_deref()
            .is_some_and(|root| root.trim().is_empty())
        {
            return Err(SeerrError::InvalidInput);
        }

        let linked = self.linked_id().await?.ok_or(SeerrError::Unlinked)?;
        if linked != seerr_user_id {
            return Err(SeerrError::Forbidden);
        }

        let has_overrides =
            req.server_id.is_some() || req.profile_id.is_some() || req.root_folder.is_some();
        let (detail, profiles) = if has_overrides {
            let (detail, profiles) = tokio::join!(
                self.fresh_detail(kind, req.tmdb_id),
                self.profile_view(kind),
            );
            (detail?, Some(profiles?))
        } else {
            (self.fresh_detail(kind, req.tmdb_id).await?, None)
        };
        if detail.id != req.tmdb_id || detail.media_type != kind {
            return Err(SeerrError::InvalidResponse);
        }
        let seasons = if kind == "movie" {
            check_movie_request(&detail)?;
            None
        } else {
            Some(plan_tv_seasons(&detail, explicit_seasons)?)
        };
        let selected = profiles
            .as_ref()
            .map(|profiles| profiles.resolve(req.server_id, req.profile_id))
            .transpose()?;
        let mut body = Map::new();
        body.insert("mediaType".into(), json!(kind));
        body.insert("mediaId".into(), json!(req.tmdb_id));
        body.insert("userId".into(), json!(seerr_user_id));
        if let Some(selected) = selected {
            if selected.option.is_4k && req.server_id.is_none() {
                return Err(SeerrError::InvalidInput);
            }
            let root = selected.option.root_folder.as_deref().map(str::trim);
            if let Some(given) = req.root_folder.as_deref() {
                match root {
                    Some(actual) if actual == given.trim() => {}
                    _ => return Err(SeerrError::InvalidInput),
                }
            }
            body.insert("serverId".into(), json!(selected.option.server_id));
            body.insert("profileId".into(), json!(selected.option.profile_id));
            if let Some(root) = root.filter(|root| !root.is_empty()) {
                body.insert("rootFolder".into(), json!(root));
            }
        }
        if let Some(seasons) = seasons {
            body.insert("seasons".into(), json!(seasons));
        }

        let response = self.post("/request", &Value::Object(body)).await?;
        let candidate = match &response {
            Value::Object(_) => &response,
            Value::Array(items) if items.len() == 1 => &items[0],
            Value::Array(items) if items.is_empty() => return Err(SeerrError::Conflict),
            _ => return Err(SeerrError::InvalidResponse),
        };
        if candidate["requestedBy"]["id"]
            .as_i64()
            .is_some_and(|owner| owner != linked)
            || candidate["media"]["tmdbId"]
                .as_i64()
                .is_some_and(|id| id != req.tmdb_id)
            || candidate["type"].as_str().is_some_and(|ty| ty != kind)
        {
            return Err(SeerrError::InvalidResponse);
        }
        summary(candidate, Some(seerr_user_id)).map_err(|_| classify_no_op(candidate))
    }

    pub async fn delete_request(&self, request_id: i64) -> R<()> {
        if request_id <= 0 {
            return Err(SeerrError::InvalidInput);
        }
        let linked = self.linked_id().await?.ok_or(SeerrError::Unlinked)?;
        let value = self
            .get(
                "/request",
                &[("take", "100"), ("sort", "added"), ("filter", "all")],
            )
            .await?;
        let results = value
            .get("results")
            .and_then(Value::as_array)
            .ok_or(SeerrError::InvalidResponse)?;
        if results.len() > 100 {
            return Err(SeerrError::InvalidResponse);
        }
        let mut matching = results
            .iter()
            .filter(|row| row["id"].as_i64() == Some(request_id));
        let raw = matching.next().ok_or(SeerrError::NotFound)?;
        if matching.next().is_some() {
            return Err(SeerrError::InvalidResponse);
        }
        let row = parse_request(raw, Some(linked))?;
        if row.requested_by_id != Some(linked) {
            return Err(SeerrError::Forbidden);
        }
        if !row.can_remove {
            return Err(SeerrError::Conflict);
        }
        self.delete(&format!("/request/{request_id}")).await
    }

    async fn read_user(&self) -> R<Option<i64>> {
        match self.linked_id().await {
            Ok(id) => Ok(id),
            Err(SeerrError::Unlinked) => Ok(None),
            Err(error) if is_auth_failure(error) => Err(error),
            Err(_) => Ok(None),
        }
    }
}

struct BaseMetadata {
    title: String,
    year: Option<String>,
    poster_path: Option<String>,
}

fn check_movie_request(detail: &SeerrDetail) -> R<()> {
    if let Some(status) = detail.media_status
        && status != 1
    {
        return Err(SeerrError::Conflict);
    }
    for request in &detail.requests {
        if !KNOWN_REQUEST_STATUSES.contains(&request.request_status) {
            return Err(SeerrError::Conflict);
        }
        if ACTIVE_REQUEST_STATUSES.contains(&request.request_status) {
            return Err(SeerrError::Conflict);
        }
    }
    Ok(())
}

fn plan_tv_seasons(detail: &SeerrDetail, explicit: Option<Vec<i32>>) -> R<Vec<i32>> {
    if !matches!(detail.media_status, None | Some(1..=5))
        || (matches!(detail.media_status, Some(2 | 3 | 5))
            && detail.seasons.iter().all(|s| s.media_status.is_none())
            && !detail
                .requests
                .iter()
                .any(|r| ACTIVE_REQUEST_STATUSES.contains(&r.request_status)))
    {
        return Err(SeerrError::Conflict);
    }
    let mut covered = HashSet::new();
    for request in &detail.requests {
        if !KNOWN_REQUEST_STATUSES.contains(&request.request_status) {
            return Err(SeerrError::Conflict);
        }
        if !ACTIVE_REQUEST_STATUSES.contains(&request.request_status) {
            continue;
        }
        if request.seasons.is_empty() {
            return Err(SeerrError::Conflict);
        }
        covered.extend(request.seasons.iter().copied());
    }
    // parse_detail already rejects duplicate season numbers and excludes specials.
    let mut eligible: Vec<i32> = detail
        .seasons
        .iter()
        .filter(|s| {
            matches!(s.media_status, None | Some(1 | 4)) && !covered.contains(&s.season_number)
        })
        .map(|s| s.season_number)
        .collect();
    eligible.sort_unstable();
    match explicit {
        Some(seasons) => {
            if seasons
                .iter()
                .any(|season| !detail.seasons.iter().any(|s| s.season_number == *season))
            {
                return Err(SeerrError::InvalidInput);
            }
            if seasons.iter().any(|season| !eligible.contains(season)) {
                return Err(SeerrError::Conflict);
            }
            Ok(seasons)
        }
        None => {
            if eligible.is_empty() {
                return Err(SeerrError::Conflict);
            }
            Ok(eligible)
        }
    }
}

fn classify_no_op(value: &Value) -> SeerrError {
    match value {
        Value::Array(items) if items.is_empty() => SeerrError::Conflict,
        Value::Object(map) => {
            let text = ["code", "status", "error", "errorCode", "message"]
                .iter()
                .filter_map(|key| map.get(*key).and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join(" ")
                .to_ascii_lowercase()
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { ' ' })
                .collect::<String>();
            const MARKERS: [&str; 7] = [
                "conflict",
                "duplicate",
                "already",
                "no eligible",
                "no seasons",
                "no available",
                "nothing to request",
            ];
            if MARKERS.iter().any(|marker| text.contains(marker)) {
                SeerrError::Conflict
            } else {
                SeerrError::InvalidResponse
            }
        }
        _ => SeerrError::InvalidResponse,
    }
}

struct ProfileEntry {
    option: SeerrProfileOption,
    active: bool,
}

struct ProfileView {
    entries: Vec<ProfileEntry>,
}

impl ProfileView {
    fn resolve(&self, server_id: Option<i32>, profile_id: Option<i32>) -> R<&ProfileEntry> {
        match (server_id, profile_id) {
            (None, None) => {
                let mut defaults = self.entries.iter().filter(|entry| entry.option.is_default);
                match (defaults.next(), defaults.next()) {
                    (Some(entry), None) => Ok(entry),
                    _ => Err(SeerrError::InvalidInput),
                }
            }
            (Some(server), Some(profile)) => self
                .entries
                .iter()
                .find(|entry| {
                    entry.option.server_id == server && entry.option.profile_id == profile
                })
                .ok_or(SeerrError::InvalidInput),
            (Some(server), None) => {
                let mut active = self
                    .entries
                    .iter()
                    .filter(|entry| entry.option.server_id == server && entry.active);
                match (active.next(), active.next()) {
                    (Some(entry), None) => Ok(entry),
                    _ => Err(SeerrError::InvalidInput),
                }
            }
            (None, Some(profile)) => {
                let mut matches = self
                    .entries
                    .iter()
                    .filter(|entry| entry.option.profile_id == profile);
                match (matches.next(), matches.next()) {
                    (Some(entry), None) => Ok(entry),
                    _ => Err(SeerrError::InvalidInput),
                }
            }
        }
    }
}

#[derive(Clone)]
struct ServerSettings {
    server_id: i32,
    is_default: Option<bool>,
    is_4k: Option<bool>,
    active_profile_id: Option<i32>,
    active_profile_name: Option<String>,
    root_folder: Option<String>,
}

struct ParsedService {
    effective: ServerSettings,
    profiles: Vec<(i32, String)>,
    root_folder: Option<String>,
}

fn object(value: &Value) -> R<&Map<String, Value>> {
    value.as_object().ok_or(SeerrError::InvalidResponse)
}

fn opt_bool(map: &Map<String, Value>, key: &str) -> R<Option<bool>> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        Some(_) => Err(SeerrError::InvalidResponse),
    }
}

fn opt_i32(map: &Map<String, Value>, key: &str) -> R<Option<i32>> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_i64()
            .and_then(|n| i32::try_from(n).ok())
            .map(Some)
            .ok_or(SeerrError::InvalidResponse),
    }
}

fn opt_string(map: &Map<String, Value>, key: &str) -> R<Option<String>> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.trim())
            .filter(|text| !text.is_empty())
            .map(str::to_owned)),
        Some(_) => Err(SeerrError::InvalidResponse),
    }
}

fn parse_server_settings(map: &Map<String, Value>) -> R<ServerSettings> {
    let server_id = map
        .get("id")
        .and_then(Value::as_i64)
        .and_then(|id| i32::try_from(id).ok())
        .filter(|&id| id >= 0)
        .ok_or(SeerrError::InvalidResponse)?;
    let root_folder = opt_string(map, "activeDirectory")?.or(opt_string(map, "rootFolder")?);
    let active_profile_id = opt_i32(map, "activeProfileId")?.filter(|&id| id > 0);
    let is_4k = match opt_bool(map, "is4k")? {
        Some(value) => Some(value),
        None => opt_bool(map, "is4K")?,
    };
    Ok(ServerSettings {
        server_id,
        is_default: opt_bool(map, "isDefault")?,
        is_4k,
        active_profile_id,
        active_profile_name: opt_string(map, "activeProfileName")?,
        root_folder,
    })
}

fn merge_server(base: &ServerSettings, detail: &ServerSettings) -> ServerSettings {
    ServerSettings {
        server_id: base.server_id,
        is_default: detail.is_default.or(base.is_default),
        is_4k: detail.is_4k.or(base.is_4k),
        active_profile_id: detail.active_profile_id.or(base.active_profile_id),
        active_profile_name: detail
            .active_profile_name
            .clone()
            .or_else(|| base.active_profile_name.clone()),
        root_folder: detail
            .root_folder
            .clone()
            .or_else(|| base.root_folder.clone()),
    }
}

fn parse_profile_list(value: &Value) -> R<Vec<(i32, String)>> {
    let items = value.as_array().ok_or(SeerrError::InvalidResponse)?;
    let mut profiles = Vec::with_capacity(items.len());
    let mut seen = HashSet::new();
    for item in items {
        let map = object(item)?;
        let id = map
            .get("id")
            .and_then(Value::as_i64)
            .and_then(|id| i32::try_from(id).ok())
            .filter(|&id| id > 0)
            .ok_or(SeerrError::InvalidResponse)?;
        let name = map
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .ok_or(SeerrError::InvalidResponse)?
            .to_owned();
        if !seen.insert(id) {
            return Err(SeerrError::InvalidResponse);
        }
        profiles.push((id, name));
    }
    Ok(profiles)
}

fn parse_service_detail(base: &ServerSettings, detail: &Value) -> R<ParsedService> {
    let mut effective = base.clone();
    let mut root_fallback = None;
    let profiles = match detail {
        Value::Array(_) => parse_profile_list(detail)?,
        Value::Object(map) => {
            if let Some(server) = map.get("server") {
                let parsed = parse_server_settings(object(server)?)?;
                if parsed.server_id != base.server_id {
                    return Err(SeerrError::InvalidResponse);
                }
                effective = merge_server(base, &parsed);
            }
            match map.get("rootFolders") {
                None | Some(Value::Null) => {}
                Some(Value::Array(folders)) => {
                    let mut paths = Vec::new();
                    for folder in folders {
                        let folder = object(folder)?;
                        if let Some(path) = folder
                            .get("path")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|path| !path.is_empty())
                        {
                            paths.push(path.to_owned());
                        }
                    }
                    if paths.len() == 1 {
                        root_fallback = paths.pop();
                    }
                }
                Some(_) => return Err(SeerrError::InvalidResponse),
            }
            match map.get("profiles") {
                Some(profiles) => parse_profile_list(profiles)?,
                None => match (
                    effective.active_profile_id,
                    effective.active_profile_name.clone(),
                ) {
                    (Some(id), Some(name)) => vec![(id, name)],
                    _ => return Err(SeerrError::InvalidResponse),
                },
            }
        }
        _ => return Err(SeerrError::InvalidResponse),
    };
    let root_folder = effective.root_folder.clone().or(root_fallback);
    effective.root_folder = root_folder.clone();
    Ok(ParsedService {
        effective,
        profiles,
        root_folder,
    })
}
