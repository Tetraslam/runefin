//! Local Seerr HTTP routes. Owns input validation, local catalog enrichment, mutation
//! single-flight guards and detached write completion. Upstream transport, caching and
//! credential resolution live in `seerr_cache`.

use std::collections::HashSet;
use std::future::Future;
use std::sync::Arc;

use axum::Json;
use axum::extract::rejection::{JsonRejection, PathRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};

use runefin_core::models::{
    SeerrCreateRequest, SeerrDetail, SeerrDiscoverPayload, SeerrProfileOption, SeerrRequestItem,
    SeerrRequestSummary, SeerrSearchResult, SeerrStatus,
};
use runefin_core::seerr::{SeerrClient, SeerrError};

use crate::AppState;
use crate::seerr_cache::Session;

const MAX_SEARCH_QUERY_CHARS: usize = 256;
const MAX_SEARCH_PAGE: u32 = 500;
const DEFAULT_REQUEST_TAKE: u32 = 50;

pub(crate) enum ApiError {
    Seerr(SeerrError),
    BadRequest(&'static str),
    Stale,
    Internal,
}

impl From<SeerrError> for ApiError {
    fn from(error: SeerrError) -> Self {
        Self::Seerr(error)
    }
}

impl ApiError {
    pub(crate) fn message(&self) -> String {
        match self {
            Self::Seerr(error) => error.to_string(),
            Self::BadRequest(message) => (*message).to_owned(),
            Self::Stale => "Seerr state changed; retry".to_owned(),
            Self::Internal => "daemon state unavailable".to_owned(),
        }
    }

    fn status_and_code(&self) -> (StatusCode, &'static str) {
        match self {
            Self::Seerr(error) => match error {
                SeerrError::NotConfigured => (StatusCode::SERVICE_UNAVAILABLE, "unconfigured"),
                SeerrError::InvalidInput => (StatusCode::BAD_REQUEST, "invalid_input"),
                SeerrError::Forbidden => (StatusCode::FORBIDDEN, "forbidden"),
                SeerrError::Unlinked => (StatusCode::FORBIDDEN, "unlinked"),
                SeerrError::NotFound => (StatusCode::NOT_FOUND, "not_found"),
                SeerrError::Conflict => (StatusCode::CONFLICT, "conflict"),
                SeerrError::Timeout => (StatusCode::GATEWAY_TIMEOUT, "timeout"),
                SeerrError::Unauthorized
                | SeerrError::Transport
                | SeerrError::InvalidResponse
                | SeerrError::Upstream(_) => (StatusCode::BAD_GATEWAY, "upstream_error"),
            },
            Self::BadRequest(_) => (StatusCode::BAD_REQUEST, "invalid_input"),
            Self::Stale => (StatusCode::CONFLICT, "stale"),
            Self::Internal => (StatusCode::INTERNAL_SERVER_ERROR, "internal"),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, code) = self.status_and_code();
        let message = self.message();
        (status, Json(json!({ "error": message, "code": code }))).into_response()
    }
}

fn bad_request(message: &'static str) -> Response {
    ApiError::BadRequest(message).into_response()
}

/// Runs a read against the current session and discards results fenced by a config change.
async fn read_through<T, F, Fut>(state: &Arc<AppState>, op: F) -> Result<T, ApiError>
where
    F: Fn(Arc<Session>) -> Fut,
    Fut: Future<Output = Result<T, SeerrError>>,
{
    let generation = state.seerr.generation();
    for attempt in 0..2 {
        let session = state.seerr.session(state).await?;
        if generation != state.seerr.generation() {
            return Err(ApiError::Stale);
        }
        let result = op(session.clone()).await;
        if !session.is_current() {
            return Err(ApiError::Stale);
        }
        if attempt == 0 && matches!(result, Err(SeerrError::Unauthorized)) {
            continue;
        }
        return result.map_err(ApiError::Seerr);
    }
    Err(ApiError::Stale)
}

async fn current_session(state: &Arc<AppState>) -> Result<Arc<Session>, ApiError> {
    // Never retry a mutation against a different account.
    state.seerr.session(state).await.map_err(ApiError::from)
}

fn enrich_cards<'a>(
    state: &AppState,
    cards: impl IntoIterator<Item = &'a mut SeerrSearchResult>,
) -> Result<(), ApiError> {
    let cards: Vec<_> = cards.into_iter().collect();
    let keys: Vec<_> = cards
        .iter()
        .map(|c| (c.media_type.as_str(), c.id, c.jellyfin_media_id.as_deref()))
        .collect();
    let matches = state
        .db
        .lock()
        .map_err(|_| ApiError::Internal)?
        .resolve_local_items(&keys);
    for (card, local) in cards.into_iter().zip(matches) {
        card.is_in_library = local.is_some();
        card.jellyfin_media_id = local.map(|item| item.item_id);
    }
    Ok(())
}

fn enrich_detail(state: &AppState, detail: &mut SeerrDetail) -> Result<(), ApiError> {
    let db = state.db.lock().map_err(|_| ApiError::Internal)?;
    detail.jellyfin_media_id = db.resolve_local_id(
        &detail.media_type,
        detail.id,
        detail.jellyfin_media_id.as_deref(),
    );
    drop(db);
    enrich_cards(state, &mut detail.similar)
}

fn enrich_requests(state: &AppState, rows: &mut [SeerrRequestItem]) -> Result<(), ApiError> {
    let keys: Vec<_> = rows
        .iter()
        .map(|r| {
            (
                r.media_type.as_str(),
                r.tmdb_id,
                r.jellyfin_media_id.as_deref(),
            )
        })
        .collect();
    let matches = state
        .db
        .lock()
        .map_err(|_| ApiError::Internal)?
        .resolve_local_items(&keys);
    for (row, local) in rows.iter_mut().zip(matches) {
        row.jellyfin_media_id = local.map(|item| {
            let label = if row.media_type == "movie" {
                "Movie"
            } else {
                "TV"
            };
            if row.title == format!("{label} #{}", row.tmdb_id) && !item.name.is_empty() {
                row.title = item.name;
            }
            if row.year.is_none() {
                row.year = item.production_year.map(|year| year.to_string());
            }
            item.item_id
        });
    }
    Ok(())
}

fn strip_private_profiles(profiles: &mut [SeerrProfileOption]) {
    for option in profiles {
        option.root_folder = None;
    }
}

fn parse_positive_id(raw: &str) -> Option<i64> {
    if raw.is_empty() || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let value: i64 = raw.parse().ok()?;
    (value > 0).then_some(value)
}

fn require_kind(kind: &str) -> Result<&'static str, ApiError> {
    match kind {
        "movie" => Ok("movie"),
        "tv" => Ok("tv"),
        _ => Err(ApiError::BadRequest("media_type must be movie or tv")),
    }
}

/// Search used by both `/seerr/search` and `/search?seerr=true`.
pub(crate) async fn search_remote(
    state: &Arc<AppState>,
    query: &str,
    page: u32,
) -> Result<Vec<SeerrSearchResult>, ApiError> {
    let trimmed = query.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_SEARCH_QUERY_CHARS {
        return Err(ApiError::BadRequest(
            "query must be 1 to 256 characters after trimming",
        ));
    }
    if page == 0 || page > MAX_SEARCH_PAGE {
        return Err(ApiError::BadRequest("page must be 1 to 500"));
    }
    let query = trimmed.to_owned();
    let mut rows = read_through(state, move |session| {
        let query = query.clone();
        async move { session.search(&query, page).await }
    })
    .await?;
    enrich_cards(state, &mut rows)?;
    Ok(rows)
}

/// Runs a Seerr write in its own task so a disconnected caller cannot stop completion
/// handling. The task owns the single-flight guard until the upstream call finishes.
fn detach_write<F, Fut, T>(
    state: Arc<AppState>,
    session: Arc<Session>,
    guard: MutationGuard,
    write: F,
    on_success: impl FnOnce(&T) -> Value + Send + 'static,
) -> tokio::task::JoinHandle<Result<T, SeerrError>>
where
    F: FnOnce(SeerrClient) -> Fut + Send + 'static,
    Fut: Future<Output = Result<T, SeerrError>> + Send + 'static,
    T: Send + 'static,
{
    tokio::spawn(async move {
        let _guard = guard;
        if !session.is_current() {
            return Err(SeerrError::Conflict);
        }
        let result = write(session.client.clone()).await;
        match result {
            Ok(value) => {
                if !session.is_current() {
                    return Err(SeerrError::Conflict);
                }
                state.seerr.invalidate(&session);
                state.emit("seerr.updated", on_success(&value));
                Ok(value)
            }
            Err(error) => {
                if evict_on_write_error(error) && session.is_current() {
                    state.seerr.invalidate(&session);
                }
                Err(error)
            }
        }
    })
}

fn evict_on_write_error(error: SeerrError) -> bool {
    matches!(
        error,
        SeerrError::Conflict
            | SeerrError::NotFound
            | SeerrError::Timeout
            | SeerrError::Transport
            | SeerrError::InvalidResponse
            | SeerrError::Upstream(_)
    )
}

struct MutationGuard {
    state: Arc<AppState>,
    key: String,
}

impl Drop for MutationGuard {
    fn drop(&mut self) {
        if let Ok(mut active) = self.state.seerr.mutations.lock() {
            active.remove(&self.key);
        }
    }
}

fn acquire_mutation(state: &Arc<AppState>, key: String) -> Result<MutationGuard, ApiError> {
    let mut active = state
        .seerr
        .mutations
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if !active.insert(key.clone()) {
        return Err(ApiError::Seerr(SeerrError::Conflict));
    }
    Ok(MutationGuard {
        state: state.clone(),
        key,
    })
}

// ---- read routes ---------------------------------------------------------

pub(crate) async fn get_status(State(state): State<Arc<AppState>>) -> Response {
    for attempt in 0..3 {
        let session = match state.seerr.session(&state).await {
            Ok(session) => session,
            Err(SeerrError::Conflict) if attempt < 2 => continue,
            Err(error) => return Json(SeerrStatus::unavailable(&error)).into_response(),
        };
        if !session.is_current() {
            if attempt < 2 {
                continue;
            }
            return Json(SeerrStatus::unavailable(&SeerrError::Conflict)).into_response();
        }
        let status = session.client.status().await;
        if session.is_current() {
            return Json(status).into_response();
        }
        if attempt == 2 {
            return Json(SeerrStatus::unavailable(&SeerrError::Conflict)).into_response();
        }
    }
    Json(SeerrStatus::unavailable(&SeerrError::Conflict)).into_response()
}

#[derive(Deserialize)]
pub(crate) struct DiscoverQuery {
    refresh: Option<String>,
}

fn parse_refresh(raw: Option<&str>) -> Result<bool, ApiError> {
    match raw.map(str::trim) {
        None | Some("") | Some("0") | Some("false") => Ok(false),
        Some("1") | Some("true") => Ok(true),
        Some(_) => Err(ApiError::BadRequest("refresh must be 1 or 0")),
    }
}

pub(crate) async fn get_discover(
    State(state): State<Arc<AppState>>,
    query: Result<Query<DiscoverQuery>, QueryRejection>,
) -> Response {
    let Ok(Query(query)) = query else {
        return bad_request("invalid query parameters");
    };
    let refresh = match parse_refresh(query.refresh.as_deref()) {
        Ok(refresh) => refresh,
        Err(error) => return error.into_response(),
    };
    let result = read_through(&state, move |session| async move {
        session.discover(refresh).await
    })
    .await;
    let mut payload: SeerrDiscoverPayload = match result {
        Ok(payload) => payload,
        Err(error) => return error.into_response(),
    };
    let shelves = [
        &mut payload.trending,
        &mut payload.movies,
        &mut payload.tv,
        &mut payload.upcoming_movies,
        &mut payload.upcoming_tv,
    ];
    if let Err(error) = enrich_cards(&state, shelves.into_iter().flatten()) {
        return error.into_response();
    }
    Json(payload).into_response()
}

#[derive(Deserialize)]
pub(crate) struct SearchQuery {
    q: String,
    page: Option<u32>,
}

pub(crate) async fn get_search(
    State(state): State<Arc<AppState>>,
    query: Result<Query<SearchQuery>, QueryRejection>,
) -> Response {
    let Ok(Query(query)) = query else {
        return bad_request("invalid query parameters");
    };
    let page = query.page.unwrap_or(1);
    match search_remote(&state, &query.q, page).await {
        Ok(rows) => Json(rows).into_response(),
        Err(error) => error.into_response(),
    }
}

pub(crate) async fn get_detail(
    State(state): State<Arc<AppState>>,
    path: Result<Path<(String, String)>, PathRejection>,
) -> Response {
    let Ok(Path((media_type, raw_id))) = path else {
        return bad_request("invalid detail path");
    };
    let kind = match require_kind(&media_type) {
        Ok(kind) => kind,
        Err(error) => return error.into_response(),
    };
    let Some(tmdb_id) = parse_positive_id(&raw_id) else {
        return bad_request("tmdb_id must be a positive integer");
    };
    let kind_owned = kind.to_owned();
    let (mut detail, profiles, profiles_error) = match read_through(&state, move |session| {
        let kind = kind_owned.clone();
        async move {
            let (detail, profiles) =
                tokio::join!(session.detail(&kind, tmdb_id), session.profiles(&kind),);
            let detail = detail?;
            match profiles {
                Ok(mut profiles) => {
                    strip_private_profiles(&mut profiles);
                    Ok((detail, profiles, None))
                }
                Err(error) => Ok((detail, Vec::new(), Some(error.to_string()))),
            }
        }
    })
    .await
    {
        Ok(value) => value,
        Err(error) => return error.into_response(),
    };
    if let Err(error) = enrich_detail(&state, &mut detail) {
        return error.into_response();
    }
    let mut response = match serde_json::to_value(&detail) {
        Ok(Value::Object(map)) => map,
        _ => return ApiError::Internal.into_response(),
    };
    response.insert(
        "profiles".into(),
        serde_json::to_value(&profiles).unwrap_or_else(|_| json!([])),
    );
    if let Some(error) = profiles_error {
        response.insert("profiles_error".into(), Value::String(error));
    }
    Json(Value::Object(response)).into_response()
}

#[derive(Deserialize)]
pub(crate) struct RequestsQuery {
    filter: Option<String>,
    take: Option<u32>,
}

pub(crate) async fn get_requests(
    State(state): State<Arc<AppState>>,
    query: Result<Query<RequestsQuery>, QueryRejection>,
) -> Response {
    let Ok(Query(query)) = query else {
        return bad_request("invalid query parameters");
    };
    let filter = query.filter.unwrap_or_else(|| "all".into());
    if !matches!(
        filter.as_str(),
        "all" | "pending" | "approved" | "processing" | "available"
    ) {
        return bad_request("filter must be all, pending, approved, processing or available");
    }
    let take = query.take.unwrap_or(DEFAULT_REQUEST_TAKE);
    if !(1..=100).contains(&take) {
        return bad_request("take must be 1 to 100");
    }
    let result = read_through(&state, move |session| {
        let filter = filter.clone();
        async move { session.requests(&filter, take).await }
    })
    .await;
    let mut rows: Vec<SeerrRequestItem> = match result {
        Ok(rows) => rows,
        Err(error) => return error.into_response(),
    };
    if let Err(error) = enrich_requests(&state, &mut rows) {
        return error.into_response();
    }
    Json(rows).into_response()
}

pub(crate) async fn get_profiles(
    State(state): State<Arc<AppState>>,
    path: Result<Path<String>, PathRejection>,
) -> Response {
    let Ok(Path(media_type)) = path else {
        return bad_request("invalid profile path");
    };
    let kind = match require_kind(&media_type) {
        Ok(kind) => kind,
        Err(error) => return error.into_response(),
    };
    let kind_owned = kind.to_owned();
    let result = read_through(&state, move |session| {
        let kind = kind_owned.clone();
        async move { session.profiles(&kind).await }
    })
    .await;
    let mut profiles = match result {
        Ok(profiles) => profiles,
        Err(error) => return error.into_response(),
    };
    strip_private_profiles(&mut profiles);
    Json(profiles).into_response()
}

// ---- write routes --------------------------------------------------------

fn validate_create(request: SeerrCreateRequest) -> Result<SeerrCreateRequest, ApiError> {
    let kind = require_kind(&request.media_type)?;
    if request.tmdb_id <= 0 {
        return Err(ApiError::BadRequest("tmdb_id must be a positive integer"));
    }
    if request.root_folder.is_some() {
        return Err(ApiError::BadRequest(
            "root_folder overrides are not allowed",
        ));
    }
    if request.server_id.is_some_and(|server| server < 0) {
        return Err(ApiError::BadRequest("server_id must not be negative"));
    }
    if request.profile_id.is_some_and(|profile| profile <= 0) {
        return Err(ApiError::BadRequest("profile_id must be positive"));
    }
    let seasons = match (kind, request.seasons) {
        ("movie", Some(_)) => {
            return Err(ApiError::BadRequest(
                "movie requests cannot include seasons",
            ));
        }
        ("movie", None) => None,
        (_, Some(seasons)) => {
            if seasons.is_empty() {
                return Err(ApiError::BadRequest("seasons must not be empty"));
            }
            let mut seen = HashSet::new();
            for &season in &seasons {
                if season <= 0 || !seen.insert(season) {
                    return Err(ApiError::BadRequest("seasons must be positive and unique"));
                }
            }
            let mut sorted = seasons;
            sorted.sort_unstable();
            Some(sorted)
        }
        (_, None) => None,
    };
    Ok(SeerrCreateRequest {
        media_type: kind.to_owned(),
        tmdb_id: request.tmdb_id,
        seasons,
        server_id: request.server_id,
        profile_id: request.profile_id,
        root_folder: None,
    })
}

pub(crate) async fn post_request(
    State(state): State<Arc<AppState>>,
    payload: Result<Json<SeerrCreateRequest>, JsonRejection>,
) -> Response {
    let Ok(Json(body)) = payload else {
        return bad_request("invalid request body");
    };
    let request = match validate_create(body) {
        Ok(request) => request,
        Err(error) => return error.into_response(),
    };
    let session = match current_session(&state).await {
        Ok(session) => session,
        Err(error) => return error.into_response(),
    };
    let identity = session.user_id.clone();
    let key = format!(
        "create:{identity}:{}:{}",
        request.media_type, request.tmdb_id
    );
    let guard = match acquire_mutation(&state, key) {
        Ok(guard) => guard,
        Err(error) => return error.into_response(),
    };
    let linked = match session
        .client
        .resolve_user_id_by_jellyfin_id(&session.user_id)
        .await
    {
        Ok(linked) => linked,
        Err(error) => return ApiError::Seerr(error).into_response(),
    };
    let Some(seerr_user_id) = linked else {
        return ApiError::Seerr(SeerrError::Unlinked).into_response();
    };
    if !session.is_current() {
        return ApiError::Stale.into_response();
    }
    let task = detach_write(
        state.clone(),
        session.clone(),
        guard,
        move |client| async move { client.create_request(&request, seerr_user_id).await },
        |summary: &SeerrRequestSummary| json!({ "action": "created", "request_id": summary.id }),
    );
    match task.await {
        Ok(Ok(summary)) => (StatusCode::CREATED, Json(summary)).into_response(),
        Ok(Err(error)) => ApiError::Seerr(error).into_response(),
        Err(_) => ApiError::Seerr(SeerrError::Transport).into_response(),
    }
}

pub(crate) async fn delete_request(
    State(state): State<Arc<AppState>>,
    path: Result<Path<String>, PathRejection>,
) -> Response {
    let Ok(Path(raw_id)) = path else {
        return bad_request("invalid request id");
    };
    let Some(request_id) = parse_positive_id(&raw_id) else {
        return bad_request("request_id must be a positive integer");
    };
    let session = match current_session(&state).await {
        Ok(session) => session,
        Err(error) => return error.into_response(),
    };
    let identity = session.user_id.clone();
    let key = format!("cancel:{identity}:{request_id}");
    let guard = match acquire_mutation(&state, key) {
        Ok(guard) => guard,
        Err(error) => return error.into_response(),
    };
    if !session.is_current() {
        return ApiError::Stale.into_response();
    }
    let task = detach_write(
        state.clone(),
        session.clone(),
        guard,
        move |client| async move { client.delete_request(request_id).await },
        move |_: &()| json!({ "action": "cancelled", "request_id": request_id }),
    );
    match task.await {
        Ok(Ok(())) => Json(json!({ "id": request_id, "cancelled": true })).into_response(),
        Ok(Err(error)) => ApiError::Seerr(error).into_response(),
        Err(_) => ApiError::Seerr(SeerrError::Transport).into_response(),
    }
}
