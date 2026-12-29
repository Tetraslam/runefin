//! Seerr core tests: resolution, wire mapping, mutations and failure boundaries.
//!
//! Everything runs against loopback stubs. Credentials are injected through
//! `resolve_with`, so tests never read or mutate process environment or invoke
//! the real `opa` binary.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::{SeerrClient, SeerrError};
use crate::config::{Config, EcosystemConfig};
use crate::{
    JellyfinClient, SeerrAuthSource, SeerrCreateRequest, SeerrProfileOption, SeerrRequestSummary,
};

const SENTINEL: &str = "seerr-sentinel-key-7f3c9a2e";
const RAW_SENTINEL: &str = "jellyfin-raw-secret-55c1de";
const JF_TOKEN: &str = "jellyfin-token-4b8e";
const ACCOUNT: &str = "11111111-1111-4111-8111-111111111111";
const ACCOUNT_COMPACT: &str = "11111111111141118111111111111111";
const OTHER: &str = "22222222-2222-4222-8222-222222222222";
const THIRD: &str = "33333333-3333-4333-8333-333333333333";
const PLUGIN_UUID: &str = "f69e946a-4b3c-4e9a-8f00-8a8d7c1b2c4d";
const IMAGE_ORIGIN: &str = "https://image.tmdb.org/t/p/";

// ---- loopback stub -------------------------------------------------------

type ReplyFuture = Pin<Box<dyn Future<Output = Reply> + Send>>;

#[derive(Clone, Debug)]
struct Reply {
    status: u16,
    reason: &'static str,
    headers: Vec<(String, String)>,
    body: String,
}

fn reason_for(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        302 => "Found",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        418 => "I'm a teapot",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "Status",
    }
}

impl Reply {
    fn json(status: u16, body: Value) -> Self {
        Self {
            status,
            reason: reason_for(status),
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: body.to_string(),
        }
    }

    fn ok(body: Value) -> Self {
        Self::json(200, body)
    }

    fn text(status: u16, body: impl Into<String>) -> Self {
        Self {
            status,
            reason: reason_for(status),
            headers: vec![("Content-Type".into(), "text/plain".into())],
            body: body.into(),
        }
    }

    fn empty(status: u16) -> Self {
        Self {
            status,
            reason: reason_for(status),
            headers: Vec::new(),
            body: String::new(),
        }
    }

    fn redirect(location: impl Into<String>) -> Self {
        Self {
            status: 302,
            reason: "Found",
            headers: vec![("Location".into(), location.into())],
            body: String::new(),
        }
    }
}

#[derive(Clone, Debug)]
struct Recorded {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    body: String,
}

fn decode_form(value: &str) -> String {
    let replaced = value.replace('+', " ");
    urlencoding::decode(&replaced)
        .map(|cow| cow.into_owned())
        .unwrap_or_else(|_| replaced)
}

impl Recorded {
    fn path(&self) -> &str {
        self.target.split('?').next().unwrap_or("")
    }

    fn query(&self) -> Vec<(String, String)> {
        let Some((_, raw)) = self.target.split_once('?') else {
            return Vec::new();
        };
        raw.split('&')
            .filter(|pair| !pair.is_empty())
            .map(|pair| {
                let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
                (decode_form(key), decode_form(value))
            })
            .collect()
    }

    fn query_value(&self, name: &str) -> Option<String> {
        self.query()
            .into_iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value)
    }

    fn query_map(&self) -> HashMap<String, String> {
        self.query().into_iter().collect()
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    fn route(&self) -> String {
        format!("{} {}", self.method, self.path())
    }

    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or(Value::Null)
    }
}

struct Stub {
    base: String,
    seen: Arc<Mutex<Vec<Recorded>>>,
}

impl Stub {
    fn requests(&self) -> Vec<Recorded> {
        self.seen.lock().unwrap().clone()
    }

    fn routes(&self) -> Vec<String> {
        self.requests().into_iter().map(|req| req.route()).collect()
    }

    fn count(&self, route: &str) -> usize {
        self.requests()
            .iter()
            .filter(|req| req.route() == route)
            .count()
    }

    fn count_path(&self, path: &str) -> usize {
        self.requests()
            .iter()
            .filter(|req| req.path() == path)
            .count()
    }
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

async fn stub_with<B, F>(build: B) -> Stub
where
    B: FnOnce(String) -> F,
    F: Fn(Recorded) -> ReplyFuture + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let handler = Arc::new(build(base.clone()));
    let seen: Arc<Mutex<Vec<Recorded>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_task = seen.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let handler = handler.clone();
            let seen = seen_task.clone();
            tokio::spawn(async move {
                let mut raw = Vec::new();
                let mut buf = [0u8; 4096];
                let head_end = loop {
                    let Ok(n) = sock.read(&mut buf).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    raw.extend_from_slice(&buf[..n]);
                    if let Some(pos) = find_bytes(&raw, b"\r\n\r\n") {
                        break pos;
                    }
                    if raw.len() > 128 * 1024 {
                        return;
                    }
                };
                let head = String::from_utf8_lossy(&raw[..head_end]).to_string();
                let mut lines = head.split("\r\n");
                let Some(request_line) = lines.next() else {
                    return;
                };
                let mut parts = request_line.split_whitespace();
                let method = parts.next().unwrap_or("").to_string();
                let target = parts.next().unwrap_or("").to_string();
                let mut headers = Vec::new();
                let mut content_length = 0usize;
                for line in lines {
                    if let Some((key, value)) = line.split_once(':') {
                        let key = key.trim().to_ascii_lowercase();
                        let value = value.trim().to_string();
                        if key == "content-length" {
                            content_length = value.parse().unwrap_or(0);
                        }
                        headers.push((key, value));
                    }
                }
                let mut body = raw[head_end + 4..].to_vec();
                while body.len() < content_length {
                    let Ok(n) = sock.read(&mut buf).await else {
                        return;
                    };
                    if n == 0 {
                        break;
                    }
                    body.extend_from_slice(&buf[..n]);
                }
                body.truncate(content_length.min(body.len()));
                let recorded = Recorded {
                    method,
                    target,
                    headers,
                    body: String::from_utf8_lossy(&body).to_string(),
                };
                seen.lock().unwrap().push(recorded.clone());
                let reply = handler(recorded).await;
                let mut out = format!(
                    "HTTP/1.1 {} {}\r\nConnection: close\r\n",
                    reply.status, reply.reason
                );
                for (key, value) in &reply.headers {
                    out.push_str(&format!("{key}: {value}\r\n"));
                }
                if reply.status != 204 && reply.status != 304 {
                    out.push_str(&format!("Content-Length: {}\r\n", reply.body.len()));
                }
                out.push_str("\r\n");
                out.push_str(&reply.body);
                let _ = sock.write_all(out.as_bytes()).await;
                let _ = sock.shutdown().await;
            });
        }
    });
    Stub { base, seen }
}

async fn stub<F>(handler: F) -> Stub
where
    F: Fn(Recorded) -> ReplyFuture + Send + Sync + 'static,
{
    stub_with(|_| handler).await
}

/// Builds a handler from a fixed `"METHOD /path"` route table.
fn table<I: Into<String>>(
    routes: Vec<(I, Reply)>,
) -> impl Fn(Recorded) -> ReplyFuture + Send + Sync + 'static {
    let routes: Vec<(String, Reply)> = routes
        .into_iter()
        .map(|(route, reply)| (route.into(), reply))
        .collect();
    move |req: Recorded| -> ReplyFuture {
        let route = req.route();
        let reply = routes
            .iter()
            .find(|(key, _)| *key == route)
            .map(|(_, reply)| reply.clone())
            .unwrap_or_else(|| Reply::text(404, "no route"));
        Box::pin(async move { reply })
    }
}

/// Answers consecutive requests from `replies`, one per connection.
async fn sequence(replies: Vec<Reply>) -> Stub {
    let counter = Arc::new(AtomicUsize::new(0));
    stub(move |_req: Recorded| -> ReplyFuture {
        let index = counter.fetch_add(1, Ordering::SeqCst);
        let reply = replies
            .get(index)
            .cloned()
            .unwrap_or_else(|| Reply::text(500, "unexpected extra request"));
        Box::pin(async move { reply })
    })
    .await
}

// ---- client helpers ------------------------------------------------------

fn base_config(seerr_url: Option<&str>, key: Option<&str>) -> Config {
    Config {
        jellyfin_url: "http://127.0.0.1:1".into(),
        ecosystem: EcosystemConfig {
            seerr_url: seerr_url.map(str::to_owned),
            seerr_api_key: key.map(str::to_owned),
            ..Default::default()
        },
        ..Default::default()
    }
}

fn plugin_config(jf_base: &str, fallback_url: Option<&str>) -> Config {
    Config {
        jellyfin_url: jf_base.to_string(),
        ecosystem: EcosystemConfig {
            seerr_url: fallback_url.map(str::to_owned),
            seerr_api_key: None,
            ..Default::default()
        },
        ..Default::default()
    }
}

async fn client_as(url: &str, key: &str, account: &str) -> SeerrClient {
    let cfg = base_config(Some(url), Some(key));
    let jf = JellyfinClient::new("http://127.0.0.1:1", "jf-unused").unwrap();
    SeerrClient::resolve_with(&cfg, &jf, account, None, async {
        panic!("opa must not run when an explicit key is present")
    })
    .await
    .unwrap()
}

async fn mk_client(url: &str, key: &str) -> SeerrClient {
    client_as(url, key, ACCOUNT).await
}

// ---- wire fixtures -------------------------------------------------------

fn user_fixture(id: i64, username: &str, jellyfin_uuid: &str) -> Value {
    json!({
        "id": id,
        "email": format!("{username}@example.test"),
        "username": username,
        "jellyfinUserId": jellyfin_uuid,
        "jellyfinUsername": username,
        "permissions": 2,
        "requestCount": 4
    })
}

fn users_payload(users: Vec<Value>, page: u64, pages: u64, total: u64) -> Value {
    json!({
        "pageInfo": { "pages": pages, "pageSize": 50, "results": total, "page": page },
        "results": users
    })
}

fn status_reply(version: &str) -> Reply {
    Reply::ok(json!({
        "version": version,
        "commitTag": "v3.4.1",
        "updateAvailable": false,
        "appData": [{ "appName": "Jellyseerr" }]
    }))
}

fn radarr_list_fixture() -> Value {
    json!([{
        "id": 0,
        "name": "Radarr",
        "isDefault": true,
        "is4k": false,
        "activeProfileId": 8,
        "activeDirectory": "/srv/media/library/movies",
        "apiKey": SENTINEL
    }])
}

fn radarr_detail_fixture() -> Value {
    json!({
        "server": {
            "id": 0,
            "name": "Radarr",
            "isDefault": true,
            "is4k": false,
            "activeProfileId": 8,
            "activeDirectory": "/srv/media/library/movies"
        },
        "profiles": [{ "id": 8, "name": "Standard" }, { "id": 9, "name": "Cinema" }],
        "rootFolders": [{ "id": 1, "freeSpace": 1024, "path": "/srv/media/library/movies" }],
        "apiKey": SENTINEL
    })
}

fn sonarr_list_fixture() -> Value {
    json!([{
        "id": 0,
        "name": "Sonarr",
        "isDefault": true,
        "is4k": false,
        "activeProfileId": 8,
        "activeDirectory": "/srv/media/library/shows",
        "apiKey": SENTINEL
    }])
}

fn sonarr_detail_fixture() -> Value {
    json!({
        "server": {
            "id": 0,
            "name": "Sonarr",
            "isDefault": true,
            "is4k": false,
            "activeProfileId": 8,
            "activeDirectory": "/srv/media/library/shows"
        },
        "profiles": [{ "id": 8, "name": "Standard" }, { "id": 9, "name": "Cinema" }],
        "rootFolders": [{ "id": 1, "freeSpace": 1024, "path": "/srv/media/library/shows" }],
        "apiKey": SENTINEL
    })
}

fn movie_detail_fixture(id: i64, media_status: Option<i32>, requests: Vec<Value>) -> Value {
    json!({
        "id": id,
        "mediaType": "movie",
        "title": "The Matrix",
        "tagline": "Welcome to the Real World.",
        "releaseDate": "1999-03-31",
        "overview": "A computer hacker learns the truth.",
        "posterPath": "/matrix.jpg",
        "backdropPath": "/matrix_bg.jpg",
        "voteAverage": 8.2,
        "runtime": 136,
        "status": "Released",
        "genres": [{ "id": 28, "name": "Action" }, { "id": 878, "name": "Science Fiction" }],
        "credits": {
            "cast": [{ "name": "Keanu Reeves" }, { "name": "Carrie-Anne Moss" }],
            "crew": [
                { "job": "Director", "name": "Lana Wachowski" },
                { "job": "Producer", "name": "Joel Silver" },
                { "job": "Director", "name": "Lilly Wachowski" }
            ]
        },
        "mediaInfo": {
            "id": 9000 + id,
            "tmdbId": id,
            "status": media_status,
            "jellyfinMediaId": "jf-item-603",
            "requests": requests,
            "downloadStatus": { "size": 1000.0, "sizeLeft": 250.0 }
        }
    })
}

fn tv_detail_with_seasons(id: i64, seasons: &[(i32, Option<i32>)], requests: Vec<Value>) -> Value {
    let metadata: Vec<Value> = seasons
        .iter()
        .map(|(number, _)| {
            let name = if *number == 0 {
                "Specials".to_string()
            } else {
                format!("Season {number}")
            };
            json!({
                "seasonNumber": number,
                "name": name,
                "episodeCount": 10,
                "airDate": "2020-01-01"
            })
        })
        .collect();
    let states: Vec<Value> = seasons
        .iter()
        .filter_map(|(number, status)| {
            status.map(|code| json!({ "seasonNumber": number, "status": code }))
        })
        .collect();
    json!({
        "id": id,
        "mediaType": "tv",
        "name": "Fixture Show",
        "firstAirDate": "2019-04-06",
        "posterPath": "/show.jpg",
        "seasons": metadata,
        "mediaInfo": {
            "id": 7000 + id,
            "tmdbId": id,
            "status": 4,
            "seasons": states,
            "requests": requests
        }
    })
}

fn request_summary_fixture(id: i64, status: i32, seasons: &[i32]) -> Value {
    json!({
        "id": id,
        "status": status,
        "createdAt": "2026-12-01T00:00:00.000Z",
        "requestedBy": { "id": 1, "displayName": "tetraslam" },
        "seasons": seasons
            .iter()
            .map(|season| json!({ "seasonNumber": season }))
            .collect::<Vec<_>>()
    })
}

#[allow(clippy::too_many_arguments)] // Preserve independent wire fields, especially the three ID namespaces.
fn request_row(
    id: i64,
    kind: &str,
    tmdb_id: i64,
    internal_id: i64,
    request_status: i32,
    media_status: Option<i32>,
    owner_id: Option<i64>,
    owner_name: &str,
    seasons: &[i32],
) -> Value {
    json!({
        "id": id,
        "status": request_status,
        "createdAt": "2026-12-01T12:00:00.000Z",
        "requestedBy": { "id": owner_id, "displayName": owner_name },
        "type": kind,
        "seasons": seasons
            .iter()
            .map(|season| json!({ "seasonNumber": season }))
            .collect::<Vec<_>>(),
        "media": {
            "id": internal_id,
            "mediaType": kind,
            "tmdbId": tmdb_id,
            "status": media_status
        }
    })
}

fn created_summary_fixture(
    id: i64,
    status: i32,
    owner_id: i64,
    owner_name: &str,
    seasons: &[i32],
) -> Value {
    json!({
        "id": id,
        "status": status,
        "createdAt": "2026-12-29T08:00:00.000Z",
        "requestedBy": { "id": owner_id, "displayName": owner_name },
        "seasons": seasons
            .iter()
            .map(|season| json!({ "seasonNumber": season }))
            .collect::<Vec<_>>(),
        "media": { "id": 9999, "tmdbId": 603, "status": 2, "mediaType": "movie" }
    })
}

async fn create_stub(detail: Value, post: Reply) -> Stub {
    let kind = detail["mediaType"].as_str().unwrap_or("movie").to_string();
    let id = detail["id"].as_i64().unwrap_or(0);
    stub(table(vec![
        (
            "GET /api/v1/user".to_string(),
            Reply::ok(users_payload(
                vec![user_fixture(1, "tetraslam", ACCOUNT)],
                1,
                1,
                1,
            )),
        ),
        (format!("GET /api/v1/{kind}/{id}"), Reply::ok(detail)),
        (
            "GET /api/v1/service/radarr".to_string(),
            Reply::ok(radarr_list_fixture()),
        ),
        (
            "GET /api/v1/service/radarr/0".to_string(),
            Reply::ok(radarr_detail_fixture()),
        ),
        (
            "GET /api/v1/service/sonarr".to_string(),
            Reply::ok(sonarr_list_fixture()),
        ),
        (
            "GET /api/v1/service/sonarr/0".to_string(),
            Reply::ok(sonarr_detail_fixture()),
        ),
        ("POST /api/v1/request".to_string(), post),
    ]))
    .await
}

fn basic_movie_req(tmdb_id: i64) -> SeerrCreateRequest {
    SeerrCreateRequest {
        media_type: "movie".into(),
        tmdb_id,
        seasons: None,
        server_id: None,
        profile_id: None,
        root_folder: None,
    }
}

fn basic_tv_req(tmdb_id: i64, seasons: Option<Vec<i32>>) -> SeerrCreateRequest {
    SeerrCreateRequest {
        media_type: "tv".into(),
        tmdb_id,
        seasons,
        server_id: None,
        profile_id: None,
        root_folder: None,
    }
}

// ---- statuses, errors and DTO wire shape ---------------------------------

#[test]
fn unavailable_status_is_inert_and_safe() {
    let errors = [
        SeerrError::NotConfigured,
        SeerrError::InvalidInput,
        SeerrError::Unauthorized,
        SeerrError::Forbidden,
        SeerrError::Unlinked,
        SeerrError::NotFound,
        SeerrError::Conflict,
        SeerrError::Timeout,
        SeerrError::Transport,
        SeerrError::InvalidResponse,
        SeerrError::Upstream(503),
    ];
    for error in errors {
        let status = crate::SeerrStatus::unavailable(&error);
        assert!(!status.configured);
        assert!(!status.active);
        assert!(status.version.is_none());
        assert!(status.source.is_none());
        assert!(status.seerr_user_id.is_none());
        let expected = error.to_string();
        assert_eq!(status.error.as_deref(), Some(expected.as_str()));
        assert!(!expected.contains(SENTINEL));
        assert!(!expected.contains("http"));
        assert!(!expected.contains("://"));
    }
    assert_eq!(
        SeerrError::Unauthorized.to_string(),
        "Seerr authentication failed"
    );
    assert_eq!(
        SeerrError::Unlinked.to_string(),
        "No Seerr account linked to this Jellyfin user"
    );
    assert_eq!(
        SeerrError::Upstream(502).to_string(),
        "Seerr returned HTTP 502"
    );
    assert_eq!(
        SeerrError::Conflict.to_string(),
        "Seerr request conflicts with current state"
    );
}

#[test]
fn wire_models_default_legacy_json_and_reject_unknown_create_fields() {
    assert_eq!(
        serde_json::to_string(&SeerrAuthSource::Config).unwrap(),
        "\"config\""
    );
    assert_eq!(
        serde_json::to_string(&SeerrAuthSource::Env).unwrap(),
        "\"env\""
    );
    assert_eq!(
        serde_json::to_string(&SeerrAuthSource::Opa).unwrap(),
        "\"opa\""
    );
    assert_eq!(
        serde_json::to_string(&SeerrAuthSource::JellyfinEnhanced).unwrap(),
        "\"jellyfin_enhanced\""
    );

    // Old persisted status and detail JSON keep parsing.
    let status: crate::SeerrStatus =
        serde_json::from_str(r#"{"configured":true,"active":false}"#).unwrap();
    assert!(status.configured && !status.active);
    assert!(status.version.is_none());
    assert!(status.source.is_none());
    assert!(status.seerr_user_id.is_none());
    assert!(status.error.is_none());

    let detail: crate::SeerrDetail =
        serde_json::from_str(r#"{"id":5,"media_type":"movie","title":"x"}"#).unwrap();
    assert_eq!(detail.id, 5);
    assert!(detail.seasons.is_empty());
    assert!(detail.similar.is_empty());
    assert!(detail.download_progress.is_none());
    assert!(detail.jellyfin_media_id.is_none());

    let card: crate::SeerrSearchResult =
        serde_json::from_str(r#"{"id":9,"media_type":"tv","title":"Show","is_in_library":true}"#)
            .unwrap();
    assert_eq!(card.id, 9);
    assert_eq!(card.media_type, "tv");
    assert!(card.is_in_library);
    assert!(card.poster_path.is_none() && card.media_status_code.is_none());

    // Create requires both identity fields and rejects unknown ones, especially user_id.
    let ok: SeerrCreateRequest =
        serde_json::from_str(r#"{"media_type":"movie","tmdb_id":42}"#).unwrap();
    assert_eq!(ok.media_type, "movie");
    assert_eq!(ok.tmdb_id, 42);
    assert!(ok.seasons.is_none());
    assert!(ok.server_id.is_none());
    assert!(ok.profile_id.is_none());
    assert!(ok.root_folder.is_none());
    for bad in [
        r#"{"media_type":"movie"}"#,
        r#"{"tmdb_id":42}"#,
        r#"{}"#,
        r#"{"media_type":"movie","tmdb_id":42,"user_id":1}"#,
        r#"{"media_type":"movie","tmdb_id":42,"userId":1}"#,
        r#"{"media_type":"movie","tmdb_id":42,"unknown":true}"#,
    ] {
        assert!(
            serde_json::from_str::<SeerrCreateRequest>(bad).is_err(),
            "{bad}"
        );
    }

    // Debug output hides root folders.
    let req = SeerrCreateRequest {
        media_type: "tv".into(),
        tmdb_id: 7,
        seasons: Some(vec![1, 2]),
        server_id: Some(0),
        profile_id: Some(8),
        root_folder: Some("/secret/path".into()),
    };
    let rendered = format!("{req:?}");
    assert!(!rendered.contains("/secret/path"), "{rendered}");
    let option = SeerrProfileOption {
        server_id: 0,
        profile_id: 8,
        name: "Standard".into(),
        root_folder: Some("/secret/path".into()),
        is_default: true,
        is_4k: false,
    };
    let rendered = format!("{option:?}");
    assert!(!rendered.contains("/secret/path"), "{rendered}");
}

#[test]
fn sanitize_url_secrets_redacts_plugin_config_fields() {
    let raw = format!(
        r#"{{"JellyseerrApiKey":"{SENTINEL}","X-Api-Key":"{SENTINEL}","other":"{RAW_SENTINEL}"}}"#
    );
    let clean = crate::sanitize_url_secrets(&raw);
    assert!(!clean.contains(SENTINEL), "{clean}");
    assert!(clean.contains("JellyseerrApiKey\":\"REDACTED"), "{clean}");
    assert!(clean.contains("X-Api-Key\":\"REDACTED"), "{clean}");
    assert!(clean.contains(RAW_SENTINEL), "{clean}");
    assert!(
        crate::sanitize_url_secrets(&format!("JellyseerrApiKey: {SENTINEL}"))
            .contains("JellyseerrApiKey: REDACTED")
    );
    assert!(
        crate::sanitize_url_secrets(&format!("X-Api-Key: {SENTINEL}"))
            .contains("X-Api-Key: REDACTED")
    );
}

// ---- credential resolution ----------------------------------------------

#[tokio::test]
async fn config_key_wins_and_never_touches_jellyfin_env_or_opa() {
    let seerr = stub(table(vec![
        ("GET /api/v1/status".to_string(), status_reply("3.4.1")),
        (
            "GET /api/v1/user".to_string(),
            Reply::ok(users_payload(
                vec![user_fixture(1, "tetraslam", ACCOUNT)],
                1,
                1,
                1,
            )),
        ),
    ]))
    .await;
    let jf = stub(table(vec![(
        "GET /Plugins".to_string(),
        Reply::ok(json!([])),
    )]))
    .await;
    let cfg = Config {
        jellyfin_url: jf.base.clone(),
        ecosystem: EcosystemConfig {
            seerr_url: Some(seerr.base.clone()),
            seerr_api_key: Some("  config-key  ".into()),
            ..Default::default()
        },
        ..Default::default()
    };
    let before = serde_json::to_string(&cfg).unwrap();
    let jf_client = JellyfinClient::new(jf.base.clone(), JF_TOKEN).unwrap();
    let client =
        SeerrClient::resolve_with(&cfg, &jf_client, ACCOUNT, Some("env-key".into()), async {
            panic!("opa must not run when config key wins")
        })
        .await
        .unwrap();
    let status = client.status().await;
    assert!(status.configured && status.active);
    assert!(matches!(status.source, Some(SeerrAuthSource::Config)));
    assert_eq!(status.version.as_deref(), Some("3.4.1"));
    assert_eq!(status.seerr_user_id, Some(1));
    assert!(status.error.is_none());

    let seen = seerr.requests();
    assert_eq!(seen.len(), 2);
    for req in &seen {
        assert_eq!(req.header("x-api-key"), Some("config-key"));
        assert!(req.header("authorization").is_none());
    }
    assert!(
        jf.requests().is_empty(),
        "explicit credentials must never probe Jellyfin for plugin config"
    );
    assert_eq!(serde_json::to_string(&cfg).unwrap(), before);
}

#[tokio::test]
async fn env_key_used_when_config_key_missing_blank_or_masked() {
    for cfg_key in [
        None,
        Some(""),
        Some("   "),
        Some("••••••••"),
        Some("REDACTED"),
        Some("********"),
    ] {
        let seerr = stub(table(vec![
            ("GET /api/v1/status".to_string(), status_reply("3.4.2")),
            (
                "GET /api/v1/user".to_string(),
                Reply::ok(users_payload(vec![user_fixture(4, "u", ACCOUNT)], 1, 1, 1)),
            ),
        ]))
        .await;
        let cfg = base_config(Some(&seerr.base), cfg_key);
        let jf = JellyfinClient::new("http://127.0.0.1:1", "unused").unwrap();
        let client =
            SeerrClient::resolve_with(&cfg, &jf, ACCOUNT, Some("  env-key  ".into()), async {
                panic!("opa must not run when the env key is present")
            })
            .await
            .unwrap();
        let status = client.status().await;
        assert!(
            matches!(status.source, Some(SeerrAuthSource::Env)),
            "cfg key {cfg_key:?}"
        );
        assert_eq!(status.seerr_user_id, Some(4));
        assert!(
            seerr
                .requests()
                .iter()
                .all(|req| req.header("x-api-key") == Some("env-key"))
        );
    }
}

#[tokio::test]
async fn opa_key_is_used_last_and_only_after_blank_or_masked_keys() {
    for env in [None, Some("  ".to_string()), Some("REDACTED".to_string())] {
        let seerr = stub(table(vec![
            ("GET /api/v1/status".to_string(), status_reply("3.4.1")),
            (
                "GET /api/v1/user".to_string(),
                Reply::ok(users_payload(vec![user_fixture(9, "u", ACCOUNT)], 1, 1, 1)),
            ),
        ]))
        .await;
        let cfg = base_config(Some(&seerr.base), Some("••••"));
        let jf = JellyfinClient::new("http://127.0.0.1:1", "unused").unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let client = SeerrClient::resolve_with(&cfg, &jf, ACCOUNT, env, async move {
            counter.fetch_add(1, Ordering::SeqCst);
            Some("  opa-key  ".into())
        })
        .await
        .unwrap();
        let status = client.status().await;
        assert!(matches!(status.source, Some(SeerrAuthSource::Opa)));
        assert_eq!(status.seerr_user_id, Some(9));
        assert!(
            seerr
                .requests()
                .iter()
                .all(|req| req.header("x-api-key") == Some("opa-key"))
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn legacy_adapter_uses_config_credentials_without_plugin_lookup() {
    let seerr = stub(table(vec![(
        "GET /api/v1/search".to_string(),
        Reply::ok(json!({ "results": [] })),
    )]))
    .await;
    let eco = EcosystemConfig {
        seerr_url: Some(seerr.base.clone()),
        seerr_api_key: Some("legacy-key".into()),
        ..Default::default()
    };
    let client = SeerrClient::legacy(&eco).await.unwrap();
    assert!(client.search("matrix", 1).await.unwrap().is_empty());
    let reqs = seerr.requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].header("x-api-key"), Some("legacy-key"));
}

#[tokio::test]
async fn resolves_rejects_unsafe_urls_and_invalid_keys_before_network() {
    let jf = stub(table(vec![(
        "GET /Plugins".to_string(),
        Reply::ok(json!([])),
    )]))
    .await;
    let jf_client = JellyfinClient::new(jf.base.clone(), JF_TOKEN).unwrap();

    let cfg = base_config(None, Some("k"));
    assert_eq!(
        SeerrClient::resolve_with(&cfg, &jf_client, ACCOUNT, None, async { None })
            .await
            .err(),
        Some(SeerrError::NotConfigured)
    );

    for bad in [
        "",
        "   ",
        "not a url",
        "ftp://example.test",
        "http://example.test",
        "https://user:pass@example.test",
        "https://example.test/?a=1",
        "https://example.test/#frag",
        "https:///nohost",
        "https://example.test\\evil",
    ] {
        let cfg = base_config(Some(bad), Some("k"));
        let err = SeerrClient::resolve_with(&cfg, &jf_client, ACCOUNT, None, async { None })
            .await
            .err();
        assert_eq!(err, Some(SeerrError::InvalidInput), "{bad}");
    }

    // Absolute https is accepted; base path trailing slash is trimmed later.
    let cfg = base_config(Some("https://seerr.example.test/base/"), Some("key"));
    assert!(
        SeerrClient::resolve_with(&cfg, &jf_client, ACCOUNT, None, async { None })
            .await
            .is_ok()
    );

    // Header-unsafe key characters are rejected before any request.
    let cfg = base_config(Some(&jf.base), Some("bad\r\nX-Injected: 1"));
    assert_eq!(
        SeerrClient::resolve_with(&cfg, &jf_client, ACCOUNT, None, async { None })
            .await
            .err(),
        Some(SeerrError::InvalidInput)
    );
    assert!(
        jf.requests().is_empty(),
        "explicit credential paths must never contact Jellyfin"
    );
}

#[tokio::test]
async fn configured_base_path_is_preserved() {
    let seerr = stub(table(vec![
        (
            "GET /nested/api/v1/status".to_string(),
            status_reply("3.4.1"),
        ),
        (
            "GET /nested/api/v1/user".to_string(),
            Reply::ok(users_payload(vec![user_fixture(1, "u", ACCOUNT)], 1, 1, 1)),
        ),
    ]))
    .await;
    let client = client_as(&format!("{}/nested/", seerr.base), "key", ACCOUNT).await;
    let status = client.status().await;
    assert!(status.active && status.configured);
    assert_eq!(seerr.count("GET /nested/api/v1/status"), 1);
    assert_eq!(seerr.count("GET /nested/api/v1/user"), 1);
}

// ---- Jellyfin Enhanced discovery ----------------------------------------

#[tokio::test]
async fn plugin_discovery_uses_name_uuid_and_mapping_and_separates_credentials() {
    let mapped = stub(table(vec![
        ("GET /api/v1/status".to_string(), status_reply("3.4.1")),
        (
            "GET /api/v1/user".to_string(),
            Reply::ok(users_payload(
                vec![user_fixture(12, "tetraslam", ACCOUNT)],
                1,
                1,
                1,
            )),
        ),
    ]))
    .await;
    let fallback = stub(table(vec![(
        "GET /api/v1/status".to_string(),
        status_reply("0.0.0"),
    )]))
    .await;

    let mapped_base = mapped.base.clone();
    let jf = stub_with(move |jf_base| {
        let mapping = format!("{jf_base}|{mapped_base}/");
        let plugins = json!([
            { "Id": "00000000-0000-4000-8000-000000000000", "Name": "Other Plugin", "Status": "Active" },
            { "Id": PLUGIN_UUID, "Name": "Jellyfin Enhanced", "Status": "Active" }
        ]);
        let config = json!({
            "JellyseerrEnabled": true,
            "JellyseerrApiKey": SENTINEL,
            "JellyseerrUrlMappings": mapping,
            "JellyfinApiKey": RAW_SENTINEL,
            "RawSecret": RAW_SENTINEL,
            "Nested": { "token": RAW_SENTINEL }
        });
        let config_route = format!("GET /Plugins/{PLUGIN_UUID}/Configuration");
        move |req: Recorded| -> ReplyFuture {
            let reply = match req.route().as_str() {
                "GET /Plugins" => Reply::ok(plugins.clone()),
                route if route == config_route => Reply::ok(config.clone()),
                _ => Reply::text(404, "no route"),
            };
            Box::pin(async move { reply })
        }
    })
    .await;

    let cfg = plugin_config(&jf.base, Some(&fallback.base));
    let before = serde_json::to_string(&cfg).unwrap();
    let jf_client = JellyfinClient::new(jf.base.clone(), JF_TOKEN).unwrap();
    let client = SeerrClient::resolve_with(&cfg, &jf_client, ACCOUNT, None, async { None })
        .await
        .unwrap();

    let status = client.status().await;
    assert!(status.configured && status.active);
    assert!(matches!(
        status.source,
        Some(SeerrAuthSource::JellyfinEnhanced)
    ));
    assert_eq!(status.seerr_user_id, Some(12));
    assert_eq!(status.version.as_deref(), Some("3.4.1"));
    assert!(status.error.is_none());

    let rendered_status = format!("{status:?} {}", serde_json::to_string(&status).unwrap());
    assert!(!rendered_status.contains(SENTINEL), "{rendered_status}");
    assert!(!rendered_status.contains(RAW_SENTINEL), "{rendered_status}");

    let jf_requests = jf.requests();
    assert_eq!(
        jf_requests.iter().map(|r| r.route()).collect::<Vec<_>>(),
        vec![
            "GET /Plugins".to_string(),
            format!("GET /Plugins/{PLUGIN_UUID}/Configuration")
        ]
    );
    for req in &jf_requests {
        assert!(
            req.header("authorization")
                .is_some_and(|value| value.contains(&format!("Token=\"{JF_TOKEN}\""))),
            "jellyfin request must carry Jellyfin auth"
        );
        assert!(req.header("x-api-key").is_none());
        assert!(!req.headers.iter().any(|(_, v)| v.contains(SENTINEL)));
    }

    let mapped_requests = mapped.requests();
    assert_eq!(mapped_requests.len(), 2);
    for req in &mapped_requests {
        assert_eq!(req.header("x-api-key"), Some(SENTINEL));
        for forbidden in ["authorization", "token", "mediabrowser"] {
            assert!(req.header(forbidden).is_none(), "{forbidden} leaked");
        }
        for (_, value) in &req.headers {
            assert!(!value.contains(JF_TOKEN));
            assert!(!value.contains(RAW_SENTINEL));
        }
    }
    assert!(
        fallback.requests().is_empty(),
        "matched mapping must be chosen over configured fallback"
    );

    // Nothing was inserted into the config as a side effect of resolution.
    assert_eq!(serde_json::to_string(&cfg).unwrap(), before);
    assert!(!before.contains(SENTINEL));
    assert!(!before.contains(RAW_SENTINEL));
}

#[tokio::test]
async fn plugin_mapping_path_mismatch_falls_back_to_configured_url() {
    let mapped = stub(table(vec![(
        "GET /api/v1/status".to_string(),
        status_reply("mapped"),
    )]))
    .await;
    let fallback = stub(table(vec![
        ("GET /api/v1/status".to_string(), status_reply("fallback")),
        (
            "GET /api/v1/user".to_string(),
            Reply::ok(users_payload(vec![user_fixture(1, "u", ACCOUNT)], 1, 1, 1)),
        ),
    ]))
    .await;
    let mapped_base = mapped.base.clone();
    let jf = stub_with(move |jf_base| {
        let mapping = format!("{jf_base}/other|{mapped_base}");
        let config = json!({
            "JellyseerrEnabled": true,
            "JellyseerrApiKey": SENTINEL,
            "JellyseerrUrlMappings": mapping,
        });
        let config_route = format!("GET /Plugins/{PLUGIN_UUID}/Configuration");
        move |req: Recorded| -> ReplyFuture {
            let reply = match req.route().as_str() {
                "GET /Plugins" => Reply::ok(json!([{
                    "Id": PLUGIN_UUID, "Name": "Jellyfin Enhanced", "Status": "Active"
                }])),
                route if route == config_route => Reply::ok(config.clone()),
                _ => Reply::text(404, "no route"),
            };
            Box::pin(async move { reply })
        }
    })
    .await;
    let cfg = plugin_config(&jf.base, Some(&fallback.base));
    let jf_client = JellyfinClient::new(jf.base.clone(), JF_TOKEN).unwrap();
    let client = SeerrClient::resolve_with(&cfg, &jf_client, ACCOUNT, None, async { None })
        .await
        .unwrap();
    let status = client.status().await;
    assert!(matches!(
        status.source,
        Some(SeerrAuthSource::JellyfinEnhanced)
    ));
    assert_eq!(status.version.as_deref(), Some("fallback"));
    assert!(mapped.requests().is_empty());
    assert_eq!(fallback.count("GET /api/v1/status"), 1);
}

#[tokio::test]
async fn plugin_mapping_normalizes_trailing_slashes_and_prefers_exact_origin() {
    let mapped = stub(table(vec![
        ("GET /api/v1/status".to_string(), status_reply("mapped")),
        (
            "GET /api/v1/user".to_string(),
            Reply::ok(users_payload(vec![user_fixture(3, "u", ACCOUNT)], 1, 1, 1)),
        ),
    ]))
    .await;
    let fallback = stub(table(vec![(
        "GET /api/v1/status".to_string(),
        status_reply("fallback"),
    )]))
    .await;
    let mapped_base = mapped.base.clone();
    let jf = stub_with(move |jf_base| {
        let mapping = format!("{jf_base}/|{mapped_base}/");
        let config = json!({
            "JellyseerrEnabled": true,
            "JellyseerrApiKey": SENTINEL,
            "JellyseerrUrlMappings": mapping,
        });
        let config_route = format!("GET /Plugins/{PLUGIN_UUID}/Configuration");
        move |req: Recorded| -> ReplyFuture {
            let reply = match req.route().as_str() {
                "GET /Plugins" => Reply::ok(json!([{
                    "Id": PLUGIN_UUID, "Name": "Jellyfin Enhanced", "Status": "Active"
                }])),
                route if route == config_route => Reply::ok(config.clone()),
                _ => Reply::text(404, "no route"),
            };
            Box::pin(async move { reply })
        }
    })
    .await;
    let cfg = plugin_config(&jf.base, Some(&fallback.base));
    let jf_client = JellyfinClient::new(jf.base.clone(), JF_TOKEN).unwrap();
    let client = SeerrClient::resolve_with(&cfg, &jf_client, ACCOUNT, None, async { None })
        .await
        .unwrap();
    let status = client.status().await;
    assert_eq!(status.version.as_deref(), Some("mapped"));
    assert_eq!(status.seerr_user_id, Some(3));
    assert_eq!(mapped.count("GET /api/v1/status"), 1);
    assert!(fallback.requests().is_empty());
}

#[tokio::test]
async fn plugin_mapping_rejects_ambiguous_and_unsafe_destinations() {
    for template in [
        "{jf}|{mapped}\n{jf}|{mapped}",
        "{jf}|{mapped}\n{jf}|https://other.example.test",
        "{jf}|https://user:pass@seerr.example.test",
        "{jf}|http://seerr.example.test",
        "{jf}|https://seerr.example.test/?a=1",
        "{jf}|https://seerr.example.test/#frag",
        "{jf}|https://",
        "{jf}|{mapped}|extra",
        "{jf}|https://seerr.example.test\\evil",
    ] {
        let mapped = stub(table(vec![(
            "GET /api/v1/status".to_string(),
            status_reply("mapped"),
        )]))
        .await;
        let fallback = stub(table(vec![(
            "GET /api/v1/status".to_string(),
            status_reply("fallback"),
        )]))
        .await;
        let mapped_base = mapped.base.clone();
        let label = template.to_string();
        let jf = stub_with(move |jf_base| {
            let mapping = template
                .replace("{jf}", &jf_base)
                .replace("{mapped}", &mapped_base);
            let config = json!({
                "JellyseerrEnabled": true,
                "JellyseerrApiKey": SENTINEL,
                "JellyseerrUrlMappings": mapping,
            });
            let config_route = format!("GET /Plugins/{PLUGIN_UUID}/Configuration");
            move |req: Recorded| -> ReplyFuture {
                let reply = match req.route().as_str() {
                    "GET /Plugins" => Reply::ok(json!([{
                        "Id": PLUGIN_UUID, "Name": "Jellyfin Enhanced", "Status": "Active"
                    }])),
                    route if route == config_route => Reply::ok(config.clone()),
                    _ => Reply::text(404, "no route"),
                };
                Box::pin(async move { reply })
            }
        })
        .await;
        let cfg = plugin_config(&jf.base, Some(&fallback.base));
        let jf_client = JellyfinClient::new(jf.base.clone(), JF_TOKEN).unwrap();
        let err = SeerrClient::resolve_with(&cfg, &jf_client, ACCOUNT, None, async { None })
            .await
            .err();
        assert_eq!(err, Some(SeerrError::InvalidInput), "{label}");
        assert!(mapped.requests().is_empty(), "{label}");
        assert!(fallback.requests().is_empty(), "{label}");
    }
}

#[tokio::test]
async fn disabled_plugin_or_disabled_seerr_config_is_not_configured() {
    // Plugin is disabled: configuration endpoint is never read.
    let jf = stub(table(vec![
        (
            "GET /Plugins".to_string(),
            Reply::ok(json!([{
                "Id": PLUGIN_UUID, "Name": "Jellyfin Enhanced", "Status": "Disabled"
            }])),
        ),
        (
            format!("GET /Plugins/{PLUGIN_UUID}/Configuration"),
            Reply::ok(json!({
                "JellyseerrEnabled": true,
                "JellyseerrApiKey": SENTINEL,
            })),
        ),
    ]))
    .await;
    let cfg = plugin_config(&jf.base, Some("http://127.0.0.1:1"));
    let jf_client = JellyfinClient::new(jf.base.clone(), JF_TOKEN).unwrap();
    assert_eq!(
        SeerrClient::resolve_with(&cfg, &jf_client, ACCOUNT, None, async { None })
            .await
            .err(),
        Some(SeerrError::NotConfigured)
    );
    assert!(
        !jf.routes()
            .iter()
            .any(|route| route.contains("Configuration"))
    );

    // Missing plugin, disabled flag, missing key, or non-bool flag.
    for config in [
        json!({ "JellyseerrEnabled": false, "JellyseerrApiKey": SENTINEL }),
        json!({ "JellyseerrEnabled": true, "JellyseerrApiKey": "   " }),
        json!({ "JellyseerrEnabled": "true", "JellyseerrApiKey": SENTINEL }),
        json!({ "JellyseerrEnabled": true }),
        json!({}),
    ] {
        let jf = stub(table(vec![
            (
                "GET /Plugins".to_string(),
                Reply::ok(json!([{
                    "Id": PLUGIN_UUID, "Name": "Jellyfin Enhanced", "Status": "Active"
                }])),
            ),
            (
                format!("GET /Plugins/{PLUGIN_UUID}/Configuration"),
                Reply::ok(config.clone()),
            ),
        ]))
        .await;
        let cfg = plugin_config(&jf.base, Some("http://127.0.0.1:1"));
        let jf_client = JellyfinClient::new(jf.base.clone(), JF_TOKEN).unwrap();
        let err = SeerrClient::resolve_with(&cfg, &jf_client, ACCOUNT, None, async { None })
            .await
            .err();
        assert_eq!(err, Some(SeerrError::NotConfigured), "{config}");
    }

    // Only an unrelated plugin is installed.
    let jf = stub(table(vec![(
        "GET /Plugins".to_string(),
        Reply::ok(json!([{
            "Id": PLUGIN_UUID, "Name": "Other Plugin", "Status": "Active"
        }])),
    )]))
    .await;
    let cfg = plugin_config(&jf.base, Some("http://127.0.0.1:1"));
    let jf_client = JellyfinClient::new(jf.base.clone(), JF_TOKEN).unwrap();
    assert_eq!(
        SeerrClient::resolve_with(&cfg, &jf_client, ACCOUNT, None, async { None })
            .await
            .err(),
        Some(SeerrError::NotConfigured)
    );
}

#[tokio::test]
async fn plugin_errors_map_to_transport_and_never_leak_raw_config() {
    // Invalid plugin id: rejected before interpolating into a URL.
    let jf = stub(table(vec![(
        "GET /Plugins".to_string(),
        Reply::ok(json!([{
            "Id": "not-a-uuid", "Name": "Jellyfin Enhanced", "Status": "Active"
        }])),
    )]))
    .await;
    let cfg = plugin_config(&jf.base, Some("http://127.0.0.1:1"));
    let jf_client = JellyfinClient::new(jf.base.clone(), JF_TOKEN).unwrap();
    assert_eq!(
        SeerrClient::resolve_with(&cfg, &jf_client, ACCOUNT, None, async { None })
            .await
            .err(),
        Some(SeerrError::Transport)
    );
    assert_eq!(jf.routes(), vec!["GET /Plugins"]);

    // Two enabled plugins with the same name are ambiguous.
    let dup = format!(
        r#"[{{"Id":"{PLUGIN_UUID}","Name":"Jellyfin Enhanced","Status":"Active"}},{{"Id":"11111111-2222-4333-8444-555555555555","Name":"Jellyfin Enhanced","Status":"Active"}}]"#
    );
    let jf = stub(table(vec![(
        "GET /Plugins".to_string(),
        Reply::ok(serde_json::from_str(&dup).unwrap()),
    )]))
    .await;
    let cfg = plugin_config(&jf.base, Some("http://127.0.0.1:1"));
    let jf_client = JellyfinClient::new(jf.base.clone(), JF_TOKEN).unwrap();
    assert_eq!(
        SeerrClient::resolve_with(&cfg, &jf_client, ACCOUNT, None, async { None })
            .await
            .err(),
        Some(SeerrError::Transport)
    );

    // Config endpoint failure: error is Transport and never echoes the body.
    let jf = stub(table(vec![
        (
            "GET /Plugins".to_string(),
            Reply::ok(json!([{
                "Id": PLUGIN_UUID, "Name": "Jellyfin Enhanced", "Status": "Active"
            }])),
        ),
        (
            format!("GET /Plugins/{PLUGIN_UUID}/Configuration"),
            Reply::text(
                500,
                format!("raw config {SENTINEL} {RAW_SENTINEL} /path?api_key=other"),
            ),
        ),
    ]))
    .await;
    let cfg = plugin_config(&jf.base, Some("http://127.0.0.1:1"));
    let jf_client = JellyfinClient::new(jf.base.clone(), JF_TOKEN).unwrap();
    let err = SeerrClient::resolve_with(&cfg, &jf_client, ACCOUNT, None, async { None })
        .await
        .err()
        .unwrap();
    assert_eq!(err, SeerrError::Transport);
    let rendered = format!("{err} {err:?}");
    assert!(!rendered.contains(SENTINEL), "{rendered}");
    assert!(!rendered.contains(RAW_SENTINEL), "{rendered}");
    assert!(!rendered.contains("api_key"), "{rendered}");
}

// ---- status and user lookup ----------------------------------------------

#[tokio::test]
async fn status_is_active_only_after_user_lookup_succeeds_and_caches_the_lookup() {
    let seerr = stub(table(vec![
        ("GET /api/v1/status".to_string(), status_reply("3.4.1")),
        (
            "GET /api/v1/user".to_string(),
            Reply::ok(users_payload(
                vec![user_fixture(7, "tetraslam", ACCOUNT_COMPACT)],
                1,
                1,
                1,
            )),
        ),
    ]))
    .await;
    let client = mk_client(&seerr.base, "k").await;
    let status = client.status().await;
    assert!(status.configured && status.active);
    assert!(matches!(status.source, Some(SeerrAuthSource::Config)));
    assert_eq!(status.version.as_deref(), Some("3.4.1"));
    assert_eq!(status.seerr_user_id, Some(7));
    assert!(status.error.is_none());

    let reqs = seerr.requests();
    assert_eq!(reqs.len(), 2);
    let user_req = reqs
        .iter()
        .find(|req| req.path() == "/api/v1/user")
        .unwrap();
    assert_eq!(
        user_req.query_map().get("take").map(String::as_str),
        Some("50")
    );
    assert_eq!(
        user_req.query_map().get("skip").map(String::as_str),
        Some("0")
    );

    // Second status reuses the cached lookup; only /status is fetched again.
    let status = client.status().await;
    assert_eq!(status.seerr_user_id, Some(7));
    assert_eq!(seerr.requests().len(), 3);
    assert_eq!(seerr.count_path("/api/v1/user"), 1);
    assert_eq!(seerr.count_path("/api/v1/status"), 2);
}

#[tokio::test]
async fn public_status_without_verified_user_is_not_active() {
    for (code, expected) in [
        (401u16, "Seerr authentication failed"),
        (403, "Seerr permission denied"),
    ] {
        let seerr = stub(table(vec![
            ("GET /api/v1/status".to_string(), status_reply("3.4.1")),
            ("GET /api/v1/user".to_string(), Reply::empty(code)),
        ]))
        .await;
        let client = mk_client(&seerr.base, "bad-key").await;
        let status = client.status().await;
        assert!(status.configured && !status.active);
        assert!(matches!(status.source, Some(SeerrAuthSource::Config)));
        assert_eq!(status.version.as_deref(), Some("3.4.1"));
        assert_eq!(status.seerr_user_id, None);
        assert_eq!(status.error.as_deref(), Some(expected));
    }
}

#[tokio::test]
async fn verified_but_unlinked_user_is_active_without_id() {
    let seerr = stub(table(vec![
        ("GET /api/v1/status".to_string(), status_reply("3.4.1")),
        (
            "GET /api/v1/user".to_string(),
            Reply::ok(users_payload(
                vec![user_fixture(1, "tetraslam", OTHER)],
                1,
                1,
                1,
            )),
        ),
    ]))
    .await;
    let client = mk_client(&seerr.base, "k").await;
    let status = client.status().await;
    assert!(status.configured && status.active);
    assert_eq!(status.seerr_user_id, None);
    assert_eq!(status.version.as_deref(), Some("3.4.1"));
    assert_eq!(
        status.error.as_deref(),
        Some("No Seerr account linked to this Jellyfin user")
    );
}

#[tokio::test]
async fn status_failure_reports_fixed_safe_errors() {
    // HTTP failure: fixed message, no body leakage, id absent because inactive.
    let seerr = stub(table(vec![
        (
            "GET /api/v1/status".to_string(),
            Reply::text(503, format!("{SENTINEL} upstream outage")),
        ),
        (
            "GET /api/v1/user".to_string(),
            Reply::ok(users_payload(vec![user_fixture(7, "u", ACCOUNT)], 1, 1, 1)),
        ),
    ]))
    .await;
    let client = mk_client(&seerr.base, "k").await;
    let status = client.status().await;
    assert!(status.configured && !status.active);
    assert!(status.version.is_none());
    assert_eq!(status.seerr_user_id, None);
    assert_eq!(status.error.as_deref(), Some("Seerr returned HTTP 503"));
    assert!(!serde_json::to_string(&status).unwrap().contains(SENTINEL));

    // Malformed or incomplete status payload.
    for payload in [
        json!({}),
        json!({ "version": "" }),
        json!({ "version": 341 }),
    ] {
        let seerr = stub(table(vec![
            ("GET /api/v1/status".to_string(), Reply::ok(payload)),
            (
                "GET /api/v1/user".to_string(),
                Reply::ok(users_payload(vec![user_fixture(7, "u", ACCOUNT)], 1, 1, 1)),
            ),
        ]))
        .await;
        let client = mk_client(&seerr.base, "k").await;
        let status = client.status().await;
        assert!(status.configured && !status.active);
        assert!(status.version.is_none());
        assert_eq!(status.seerr_user_id, None);
        assert_eq!(status.error.as_deref(), Some("Invalid Seerr response"));
    }
}

#[tokio::test]
async fn user_lookup_pages_compares_uuid_forms_and_scans_all_pages() {
    let seerr = stub(table(vec![
        (
            "GET /api/v1/user".to_string(),
            Reply::ok(users_payload(
                vec![user_fixture(11, "a", OTHER), user_fixture(12, "b", THIRD)],
                1,
                2,
                4,
            )),
        ),
        (
            "GET /api/v1/user".to_string(),
            Reply::ok(users_payload(
                vec![
                    user_fixture(13, "c", &ACCOUNT_COMPACT.to_ascii_uppercase()),
                    user_fixture(14, "d", "44444444-4444-4444-8444-444444444444"),
                ],
                2,
                2,
                4,
            )),
        ),
    ]))
    .await;
    // The table returns page 1 for every /user request, so use the sequence
    // of page payloads by switching on the skip offset instead.
    let page1 = users_payload(
        vec![user_fixture(11, "a", OTHER), user_fixture(12, "b", THIRD)],
        1,
        2,
        4,
    );
    let page2 = users_payload(
        vec![
            user_fixture(13, "c", &ACCOUNT_COMPACT.to_ascii_uppercase()),
            user_fixture(14, "d", "44444444-4444-4444-8444-444444444444"),
        ],
        2,
        2,
        4,
    );
    let seerr2 = stub(move |req: Recorded| -> ReplyFuture {
        let skip = req.query_value("skip").unwrap_or_default();
        let reply = match skip.as_str() {
            "0" => Reply::ok(page1.clone()),
            "2" => Reply::ok(page2.clone()),
            _ => Reply::text(500, "unexpected skip"),
        };
        Box::pin(async move { reply })
    })
    .await;
    drop(seerr);

    let client = mk_client(&seerr2.base, "k").await;
    assert_eq!(
        client.resolve_user_id_by_jellyfin_id(ACCOUNT).await,
        Ok(Some(13))
    );
    let reqs = seerr2.requests();
    assert_eq!(reqs.len(), 2);
    assert_eq!(
        reqs[0].query_map().get("skip").map(String::as_str),
        Some("0")
    );
    assert_eq!(
        reqs[1].query_map().get("skip").map(String::as_str),
        Some("2")
    );
    for req in &reqs {
        assert_eq!(req.query_map().get("take").map(String::as_str), Some("50"));
    }

    // Every page is scanned even after a match, to detect duplicates.
    assert_eq!(
        client.resolve_user_id_by_jellyfin_id(THIRD).await,
        Ok(Some(12))
    );
    assert_eq!(seerr2.requests().len(), 4);
}

#[tokio::test]
async fn user_lookup_ignores_names_and_owner_defaults() {
    let seerr = stub(table(vec![(
        "GET /api/v1/user".to_string(),
        Reply::ok(users_payload(
            vec![
                user_fixture(1, "tetraslam", OTHER),
                user_fixture(2, "someone", THIRD),
            ],
            1,
            1,
            2,
        )),
    )]))
    .await;
    let client = mk_client(&seerr.base, "k").await;
    assert_eq!(
        client.resolve_user_id_by_jellyfin_id(ACCOUNT).await,
        Ok(None)
    );
    assert_eq!(seerr.requests().len(), 1);
}

#[tokio::test]
async fn user_lookup_fails_closed_on_repeated_incomplete_or_ambiguous_pages() {
    let cases: Vec<Vec<Reply>> = vec![
        // Repeated user id on a later page.
        vec![
            Reply::ok(users_payload(
                vec![user_fixture(1, "a", OTHER), user_fixture(2, "b", THIRD)],
                1,
                2,
                4,
            )),
            Reply::ok(users_payload(
                vec![user_fixture(2, "b", THIRD), user_fixture(3, "c", ACCOUNT)],
                2,
                2,
                4,
            )),
        ],
        // Same Jellyfin UUID matched to two Seerr ids.
        vec![Reply::ok(users_payload(
            vec![user_fixture(1, "a", ACCOUNT), user_fixture(2, "b", ACCOUNT)],
            1,
            1,
            2,
        ))],
        // Total count larger than rows on the last page.
        vec![Reply::ok(users_payload(
            vec![user_fixture(1, "a", OTHER)],
            1,
            1,
            5,
        ))],
        // Page total changes between pages.
        vec![
            Reply::ok(users_payload(
                vec![user_fixture(1, "a", OTHER), user_fixture(2, "b", THIRD)],
                1,
                2,
                2,
            )),
            Reply::ok(users_payload(vec![user_fixture(3, "c", ACCOUNT)], 2, 2, 3)),
        ],
        // results is not an array.
        vec![Reply::ok(json!({
            "pageInfo": { "pages": 1, "results": 1 },
            "results": {}
        }))],
        // User row missing a positive id.
        vec![Reply::ok(users_payload(
            vec![json!({ "username": "a", "jellyfinUserId": ACCOUNT })],
            1,
            1,
            1,
        ))],
        // Page claims more pages but returns an empty page.
        vec![Reply::ok(users_payload(vec![], 1, 5, 3))],
        // Page metadata index does not match the requested page.
        vec![Reply::ok(users_payload(
            vec![user_fixture(1, "a", OTHER)],
            2,
            2,
            1,
        ))],
        // More than 50 rows on one page.
        vec![Reply::ok(users_payload(
            (1..=51).map(|id| user_fixture(id, "u", OTHER)).collect(),
            1,
            1,
            51,
        ))],
    ];
    for (index, replies) in cases.into_iter().enumerate() {
        let seerr = sequence(replies).await;
        let client = mk_client(&seerr.base, "k").await;
        let err = client
            .resolve_user_id_by_jellyfin_id(ACCOUNT)
            .await
            .unwrap_err();
        assert_eq!(err, SeerrError::InvalidResponse, "case {index}");
    }
}

#[tokio::test]
async fn user_lookup_rejects_bad_inputs_without_requests() {
    let seerr = stub(table(vec![(
        "GET /api/v1/user".to_string(),
        Reply::ok(users_payload(vec![], 1, 1, 0)),
    )]))
    .await;
    let client = mk_client(&seerr.base, "k").await;
    for bad in [
        "",
        "  ",
        "not-a-uuid",
        "00000000-0000-0000-0000-000000000000",
        "11111111-1111-4111-8111-11111111111",
        "{}",
    ] {
        assert_eq!(
            client.resolve_user_id_by_jellyfin_id(bad).await,
            Err(SeerrError::InvalidInput),
            "{bad}"
        );
    }
    assert!(seerr.requests().is_empty());
    assert_eq!(
        client
            .resolve_user_id_by_jellyfin_id(&ACCOUNT.to_ascii_uppercase())
            .await,
        Ok(None)
    );
    assert_eq!(seerr.requests().len(), 1);
}

#[tokio::test]
async fn linked_user_lookup_is_cached_and_reused_by_detail() {
    let seerr = stub(table(vec![
        ("GET /api/v1/status".to_string(), status_reply("3.4.1")),
        (
            "GET /api/v1/user".to_string(),
            Reply::ok(users_payload(vec![user_fixture(5, "u", ACCOUNT)], 1, 1, 1)),
        ),
        (
            "GET /api/v1/movie/603".to_string(),
            Reply::ok(movie_detail_fixture(603, None, vec![])),
        ),
        (
            "GET /api/v1/movie/603/similar".to_string(),
            Reply::ok(json!({ "results": [] })),
        ),
    ]))
    .await;
    let client = mk_client(&seerr.base, "k").await;
    assert_eq!(client.status().await.seerr_user_id, Some(5));
    assert_eq!(client.status().await.seerr_user_id, Some(5));
    let detail = client.detail("movie", 603).await.unwrap();
    assert_eq!(detail.id, 603);
    assert_eq!(seerr.count_path("/api/v1/user"), 1);
}

#[tokio::test]
async fn switched_and_compact_identities_resolve_per_client() {
    let seerr = stub(table(vec![
        ("GET /api/v1/status".to_string(), status_reply("3.4.1")),
        (
            "GET /api/v1/user".to_string(),
            Reply::ok(users_payload(
                vec![
                    user_fixture(1, "alice", ACCOUNT),
                    user_fixture(2, "bob", OTHER),
                ],
                1,
                1,
                2,
            )),
        ),
    ]))
    .await;
    let alice = client_as(&seerr.base, "k", ACCOUNT).await;
    let bob = client_as(&seerr.base, "k", &OTHER.to_ascii_uppercase()).await;
    let unlinked = client_as(&seerr.base, "k", THIRD).await;
    assert_eq!(alice.status().await.seerr_user_id, Some(1));
    assert_eq!(bob.status().await.seerr_user_id, Some(2));
    let status = unlinked.status().await;
    assert!(status.active);
    assert_eq!(status.seerr_user_id, None);
    assert_eq!(
        status.error.as_deref(),
        Some("No Seerr account linked to this Jellyfin user")
    );
}

// ---- search and discover -------------------------------------------------

#[tokio::test]
async fn search_encodes_spaces_as_percent_20_on_the_wire() {
    let seerr = stub(table(vec![(
        "GET /api/v1/search",
        Reply::ok(json!({"results": []})),
    )]))
    .await;
    let client = mk_client(&seerr.base, "k").await;
    client.search("Breaking Bad", 1).await.unwrap();
    let target = &seerr.requests()[0].target;
    assert!(target.contains("query=Breaking%20Bad"), "{target}");
    assert!(!target.contains('+'), "{target}");
}

#[tokio::test]
async fn search_encodes_query_and_maps_cards_realistically() {
    let results = json!({
        "page": 2,
        "totalPages": 3,
        "totalResults": 7,
        "results": [
            {
                "id": 603,
                "mediaType": "movie",
                "title": "The Matrix",
                "releaseDate": "1999-03-31",
                "overview": "A hacker learns the truth.",
                "posterPath": "/abc123.jpg",
                "backdropPath": "/back1.webp",
                "voteAverage": 8.2,
                "mediaInfo": {
                    "status": 5,
                    "jellyfinMediaId": "jf-item-88",
                    "requests": [
                        { "id": 1, "status": 3, "createdAt": "2026-01-01T00:00:00Z" },
                        { "id": 2, "status": 2, "createdAt": "2026-01-02T00:00:00Z" },
                        { "id": 3, "status": 1, "createdAt": "2026-01-03T00:00:00Z" }
                    ]
                }
            },
            {
                "id": 1399,
                "mediaType": "tv",
                "name": "Game of Thrones",
                "firstAirDate": "2011-04-17",
                "overview": "",
                "posterPath": "/got.jpg",
                "mediaInfo": {
                    "status": 4,
                    "jellyfinItemId": "jf-show-9",
                    "requests": [{ "id": 4, "status": 5, "createdAt": "2026-02-01T00:00:00Z" }]
                }
            },
            { "id": 603, "mediaType": "movie", "title": "Duplicate Matrix" },
            { "id": 287, "mediaType": "person", "name": "Someone" },
            {
                "id": 500,
                "mediaType": "movie",
                "title": "Hacked Poster",
                "releaseDate": "TBD",
                "posterPath": "https://evil.test/x.jpg",
                "backdropPath": "/../escape.jpg",
                "mediaInfo": { "status": 6 }
            },
            { "id": 604, "mediaType": "tv", "name": "No Media Info" }
        ]
    });
    let seerr = stub(table(vec![(
        "GET /api/v1/search".to_string(),
        Reply::ok(results),
    )]))
    .await;
    let client = mk_client(&seerr.base, "search-key").await;
    let cards = client.search("  Neon Genesis  ", 2).await.unwrap();
    assert_eq!(cards.len(), 4);

    let req = &seerr.requests()[0];
    assert_eq!(req.method, "GET");
    assert_eq!(req.path(), "/api/v1/search");
    assert_eq!(req.query_value("query").as_deref(), Some("Neon Genesis"));
    assert_eq!(req.query_value("page").as_deref(), Some("2"));
    assert_eq!(req.header("x-api-key"), Some("search-key"));
    assert_eq!(seerr.requests().len(), 1);

    let matrix = &cards[0];
    assert_eq!(matrix.id, 603);
    assert_eq!(matrix.media_type, "movie");
    assert_eq!(matrix.title, "The Matrix");
    assert_eq!(matrix.year.as_deref(), Some("1999"));
    assert_eq!(
        matrix.overview.as_deref(),
        Some("A hacker learns the truth.")
    );
    assert_eq!(
        matrix.poster_path.as_deref(),
        Some(format!("{IMAGE_ORIGIN}w342/abc123.jpg").as_str())
    );
    assert_eq!(
        matrix.backdrop_path.as_deref(),
        Some(format!("{IMAGE_ORIGIN}w1280/back1.webp").as_str())
    );
    assert_eq!(matrix.vote_average, Some(8.2));
    assert_eq!(matrix.jellyfin_media_id.as_deref(), Some("jf-item-88"));
    assert_eq!(matrix.media_status_code, Some(5));
    assert_eq!(matrix.status.as_deref(), Some("Available"));
    assert_eq!(matrix.request_status_code, Some(1));
    assert!(!matrix.is_in_library);

    let show = &cards[1];
    assert_eq!(show.id, 1399);
    assert_eq!(show.media_type, "tv");
    assert_eq!(show.title, "Game of Thrones");
    assert_eq!(show.year.as_deref(), Some("2011"));
    assert!(show.overview.is_none());
    assert_eq!(
        show.poster_path.as_deref(),
        Some(format!("{IMAGE_ORIGIN}w342/got.jpg").as_str())
    );
    assert_eq!(show.status.as_deref(), Some("Partially Available"));
    assert_eq!(show.media_status_code, Some(4));
    assert_eq!(show.request_status_code, Some(5));
    assert_eq!(show.jellyfin_media_id.as_deref(), Some("jf-show-9"));

    let hacked = &cards[2];
    assert_eq!(hacked.id, 500);
    assert_eq!(hacked.title, "Hacked Poster");
    assert!(hacked.year.is_none());
    assert!(hacked.poster_path.is_none());
    assert!(hacked.backdrop_path.is_none());
    assert_eq!(hacked.status.as_deref(), Some("Unknown"));
    assert_eq!(hacked.media_status_code, Some(6));
    assert!(hacked.request_status_code.is_none());

    let bare = &cards[3];
    assert_eq!(bare.id, 604);
    assert!(bare.status.is_none());
    assert!(bare.media_status_code.is_none());
    assert!(bare.request_status_code.is_none());
    assert!(bare.jellyfin_media_id.is_none());

    // Blank search never touches the network.
    for blank in ["", "   ", "\t"] {
        assert!(client.search(blank, 1).await.unwrap().is_empty());
    }
    assert_eq!(seerr.requests().len(), 1);

    // Invalid paging/query bounds fail before the network.
    let long = "a".repeat(257);
    for (query, page) in [("x", 0), ("x", 501), (long.as_str(), 1)] {
        assert_eq!(
            client.search(query, page).await.unwrap_err(),
            SeerrError::InvalidInput
        );
    }
    assert_eq!(seerr.requests().len(), 1);

    // Boundary query length and page are accepted.
    let max_query = "a".repeat(256);
    assert!(client.search(&max_query, 500).await.is_ok());
    assert_eq!(seerr.requests().len(), 2);
}

#[tokio::test]
async fn search_rejects_malformed_cards() {
    let bad_payloads = vec![
        json!({}),
        json!({ "results": "nope" }),
        json!({ "results": [{ "mediaType": "movie", "title": "No Id" }] }),
        json!({ "results": [{ "id": 0, "mediaType": "movie", "title": "Zero Id" }] }),
        json!({ "results": [{ "id": -3, "mediaType": "movie", "title": "Negative Id" }] }),
        json!({ "results": [{ "id": 5, "mediaType": "movie" }] }),
        json!({ "results": [{ "id": 5, "mediaType": "movie", "title": "   " }] }),
        json!({ "results": [{ "id": 5, "mediaType": "movie", "title": "x", "mediaInfo": { "status": "5" } }] }),
        json!({ "results": [{ "id": 5, "title": "Missing Type" }] }),
    ];
    for payload in bad_payloads {
        let seerr = stub(table(vec![(
            "GET /api/v1/search".to_string(),
            Reply::ok(payload.clone()),
        )]))
        .await;
        let client = mk_client(&seerr.base, "k").await;
        assert_eq!(
            client.search("x", 1).await.unwrap_err(),
            SeerrError::InvalidResponse,
            "{payload}"
        );
    }
}

#[tokio::test]
async fn discover_returns_deduped_shelves_with_typed_fallback() {
    let seerr = stub(move |req: Recorded| -> ReplyFuture {
        let reply = match req.path() {
            "/api/v1/discover/trending" => Reply::ok(json!({ "results": [
                { "id": 603, "mediaType": "movie", "title": "Matrix" },
                { "id": 603, "mediaType": "movie", "title": "Matrix duplicate" },
                { "id": 1399, "mediaType": "tv", "name": "Thrones" },
                { "id": 9, "mediaType": "person", "name": "Person" }
            ] })),
            "/api/v1/discover/movies" => Reply::ok(json!({ "results": [
                { "id": 10, "title": "No Type Falls Back" },
                { "id": 11, "mediaType": "movie", "title": "Tenet" },
                { "id": 11, "mediaType": "movie", "title": "Tenet duplicate" }
            ] })),
            "/api/v1/discover/tv" => Reply::ok(json!({ "results": [
                { "id": 20, "mediaType": "tv", "name": "Show" }
            ] })),
            "/api/v1/discover/movies/upcoming" => Reply::ok(json!({ "results": [
                { "id": 603, "mediaType": "movie", "title": "Matrix upcoming" }
            ] })),
            "/api/v1/discover/tv/upcoming" => Reply::ok(json!({ "results": [] })),
            "/api/v1/status" => status_reply("3.4.1"),
            "/api/v1/user" => {
                Reply::ok(users_payload(vec![user_fixture(1, "u", ACCOUNT)], 1, 1, 1))
            }
            _ => Reply::text(404, "no route"),
        };
        Box::pin(async move { reply })
    })
    .await;
    let client = mk_client(&seerr.base, "k").await;
    let payload = client.discover_home().await.unwrap();

    let pairs = |rows: &[crate::SeerrSearchResult]| {
        rows.iter()
            .map(|row| (row.media_type.clone(), row.id))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        pairs(&payload.trending),
        vec![("movie".to_string(), 603), ("tv".to_string(), 1399)]
    );
    assert_eq!(
        pairs(&payload.movies),
        vec![("movie".to_string(), 10), ("movie".to_string(), 11)]
    );
    assert_eq!(payload.movies[0].title, "No Type Falls Back");
    assert_eq!(pairs(&payload.tv), vec![("tv".to_string(), 20)]);
    // Same id on a different shelf survives shelf-local dedupe.
    assert_eq!(
        pairs(&payload.upcoming_movies),
        vec![("movie".to_string(), 603)]
    );
    assert!(payload.upcoming_movies[0].title == "Matrix upcoming");
    assert!(payload.upcoming_tv.is_empty());

    assert!(payload.status.configured && payload.status.active);
    assert_eq!(payload.status.version.as_deref(), Some("3.4.1"));
    assert_eq!(payload.status.seerr_user_id, Some(1));

    let reqs = seerr.requests();
    let shelf_requests: Vec<_> = reqs
        .iter()
        .filter(|req| req.path().starts_with("/api/v1/discover/"))
        .collect();
    assert_eq!(shelf_requests.len(), 5);
    for req in shelf_requests {
        assert_eq!(req.method, "GET");
        assert_eq!(req.query_value("page").as_deref(), Some("1"));
        assert_eq!(req.header("x-api-key"), Some("k"));
    }
}

#[tokio::test]
async fn discover_partial_failure_keeps_other_shelves_and_reports_safe_error() {
    let seerr = stub(move |req: Recorded| -> ReplyFuture {
        let reply = match req.path() {
            "/api/v1/discover/trending" => Reply::ok(json!({ "results": [
                { "id": 603, "mediaType": "movie", "title": "Matrix" }
            ] })),
            "/api/v1/discover/movies" => Reply::text(503, format!("{SENTINEL} outage")),
            "/api/v1/discover/tv" => Reply::ok(json!({ "results": [
                { "id": 20, "mediaType": "tv", "name": "Show" }
            ] })),
            "/api/v1/discover/movies/upcoming" => Reply::ok(json!({ "results": [] })),
            "/api/v1/discover/tv/upcoming" => Reply::ok(json!({ "results": [] })),
            "/api/v1/status" => status_reply("3.4.1"),
            "/api/v1/user" => {
                Reply::ok(users_payload(vec![user_fixture(1, "u", ACCOUNT)], 1, 1, 1))
            }
            _ => Reply::text(404, "no route"),
        };
        Box::pin(async move { reply })
    })
    .await;
    let client = mk_client(&seerr.base, "k").await;
    let payload = client.discover_home().await.unwrap();
    assert!(payload.movies.is_empty());
    assert_eq!(payload.trending.len(), 1);
    assert_eq!(payload.tv.len(), 1);
    assert!(payload.status.configured && payload.status.active);
    assert_eq!(
        payload.status.error.as_deref(),
        Some("Seerr returned HTTP 503")
    );
    assert!(!serde_json::to_string(&payload).unwrap().contains(SENTINEL));
}

#[tokio::test]
async fn discover_malformed_shelf_is_a_partial_failure_with_safe_message() {
    let seerr = stub(move |req: Recorded| -> ReplyFuture {
        let reply = match req.path() {
            "/api/v1/discover/trending" => Reply::ok(json!({ "results": "bad" })),
            "/api/v1/status" => status_reply("3.4.1"),
            "/api/v1/user" => Reply::ok(users_payload(vec![], 1, 1, 0)),
            _ => Reply::ok(json!({ "results": [] })),
        };
        Box::pin(async move { reply })
    })
    .await;
    let client = mk_client(&seerr.base, "k").await;
    let payload = client.discover_home().await.unwrap();
    assert!(payload.trending.is_empty());
    assert_eq!(
        payload.status.error.as_deref(),
        Some("Invalid Seerr response")
    );
}

#[tokio::test]
async fn discover_all_failed_or_auth_failure_returns_error() {
    // All shelves fail: error, and /status is never called.
    let seerr =
        stub(move |_req: Recorded| -> ReplyFuture { Box::pin(async { Reply::text(503, "down") }) })
            .await;
    let client = mk_client(&seerr.base, "k").await;
    assert_eq!(
        client.discover_home().await.unwrap_err(),
        SeerrError::Upstream(503)
    );
    let reqs = seerr.requests();
    assert_eq!(reqs.len(), 5, "all shelves attempted");
    assert!(
        reqs.iter()
            .all(|req| req.path().starts_with("/api/v1/discover/"))
    );
    assert!(reqs.iter().all(|req| req.path() != "/api/v1/status"));

    // One auth failure wins over otherwise healthy shelves.
    let seerr = stub(move |req: Recorded| -> ReplyFuture {
        let reply = if req.path() == "/api/v1/discover/tv" {
            Reply::empty(401)
        } else {
            Reply::ok(json!({ "results": [] }))
        };
        Box::pin(async move { reply })
    })
    .await;
    let client = mk_client(&seerr.base, "k").await;
    assert_eq!(
        client.discover_home().await.unwrap_err(),
        SeerrError::Unauthorized
    );
    assert_eq!(seerr.requests().len(), 5);
    assert!(
        seerr
            .requests()
            .iter()
            .all(|req| req.path() != "/api/v1/status")
    );
}

// ---- detail --------------------------------------------------------------

#[tokio::test]
async fn detail_maps_movie_fixture_requests_and_similar() {
    let main = movie_detail_fixture(
        603,
        Some(4),
        vec![json!({
            "id": 51,
            "status": 1,
            "createdAt": "2026-12-01T10:00:00.000Z",
            "requestedBy": { "id": 1, "displayName": "tetraslam" },
            "seasons": []
        })],
    );
    let similar = json!({
        "page": 1,
        "results": [
            { "id": 604, "mediaType": "movie", "title": "Matrix Reloaded", "releaseDate": "2003-05-15" },
            { "id": 605, "mediaType": "movie", "title": "Matrix Revolutions", "releaseDate": "2003-11-05" }
        ]
    });
    let seerr = stub(table(vec![
        (
            "GET /api/v1/user".to_string(),
            Reply::ok(users_payload(
                vec![user_fixture(1, "tetraslam", ACCOUNT)],
                1,
                1,
                1,
            )),
        ),
        ("GET /api/v1/movie/603".to_string(), Reply::ok(main)),
        (
            "GET /api/v1/movie/603/similar".to_string(),
            Reply::ok(similar),
        ),
    ]))
    .await;
    let client = mk_client(&seerr.base, "k").await;
    let detail = client.detail("movie", 603).await.unwrap();

    assert_eq!(detail.id, 603);
    assert_eq!(detail.media_type, "movie");
    assert_eq!(detail.title, "The Matrix");
    assert_eq!(
        detail.tagline.as_deref(),
        Some("Welcome to the Real World.")
    );
    assert_eq!(detail.year.as_deref(), Some("1999"));
    assert_eq!(
        detail.overview.as_deref(),
        Some("A computer hacker learns the truth.")
    );
    assert_eq!(detail.runtime_mins, Some(136));
    assert_eq!(detail.vote_average, Some(8.2));
    assert_eq!(detail.status_text.as_deref(), Some("Released"));
    assert_eq!(detail.media_status, Some(4));
    assert_eq!(detail.jellyfin_media_id.as_deref(), Some("jf-item-603"));
    assert_eq!(
        detail.poster_path.as_deref(),
        Some(format!("{IMAGE_ORIGIN}w342/matrix.jpg").as_str())
    );
    assert_eq!(
        detail.backdrop_path.as_deref(),
        Some(format!("{IMAGE_ORIGIN}w1280/matrix_bg.jpg").as_str())
    );
    assert_eq!(detail.genres, vec!["Action", "Science Fiction"]);
    assert_eq!(detail.cast, vec!["Keanu Reeves", "Carrie-Anne Moss"]);
    assert_eq!(detail.directors, vec!["Lana Wachowski", "Lilly Wachowski"]);
    assert!(detail.seasons.is_empty());
    assert_eq!(detail.requests.len(), 1);
    let summary = &detail.requests[0];
    assert_eq!(summary.id, 51);
    assert_eq!(summary.request_status, 1);
    assert_eq!(summary.requested_by.as_deref(), Some("tetraslam"));
    assert_eq!(
        summary.created_at.as_deref(),
        Some("2026-12-01T10:00:00.000Z")
    );
    assert!(summary.seasons.is_empty());
    assert!(summary.can_remove);
    assert_eq!(detail.download_progress, Some(75.0));

    let titles: Vec<_> = detail
        .similar
        .iter()
        .map(|row| row.title.as_str())
        .collect();
    assert_eq!(titles, vec!["Matrix Reloaded", "Matrix Revolutions"]);

    let reqs = seerr.requests();
    assert_eq!(reqs.len(), 3);
    let main_req = reqs
        .iter()
        .find(|req| req.path() == "/api/v1/movie/603")
        .unwrap();
    assert!(main_req.query().is_empty());
    let similar_req = reqs
        .iter()
        .find(|req| req.path() == "/api/v1/movie/603/similar")
        .unwrap();
    assert_eq!(similar_req.query_value("page").as_deref(), Some("1"));
    for req in &reqs {
        assert_eq!(req.header("x-api-key"), Some("k"));
    }
}

#[tokio::test]
async fn detail_joins_tv_seasons_by_number_and_excludes_specials() {
    let main = json!({
        "id": 1399,
        "mediaType": "tv",
        "name": "Game of Thrones",
        "firstAirDate": "2011-04-17",
        "episodeRunTime": [57, 60],
        "status": "Returning Series",
        "seasons": [
            { "seasonNumber": 0, "name": "Specials", "episodeCount": 12, "airDate": "2011-01-01" },
            { "seasonNumber": 1, "name": "Season 1", "episodeCount": 10, "airDate": "2011-04-17" },
            { "seasonNumber": 2, "name": "Season 2", "episodeCount": 10, "airDate": "2012-04-01" },
            { "seasonNumber": 3, "episodeCount": 10 }
        ],
        "mediaInfo": {
            "id": 7000,
            "tmdbId": 1399,
            "status": 4,
            "seasons": [
                { "seasonNumber": 2, "status": 5 },
                { "seasonNumber": 0, "status": 5 },
                { "seasonNumber": 1, "status": 4 },
                { "seasonNumber": 3, "status": 2 }
            ],
            "requests": [{
                "id": 7,
                "status": 1,
                "createdAt": "2026-12-02T00:00:00.000Z",
                "requestedBy": { "id": 1, "displayName": "tetraslam" },
                "seasons": [{ "seasonNumber": 1 }]
            }]
        }
    });
    let seerr = stub(table(vec![
        (
            "GET /api/v1/user".to_string(),
            Reply::ok(users_payload(vec![], 1, 1, 0)),
        ),
        ("GET /api/v1/tv/1399".to_string(), Reply::ok(main)),
        (
            "GET /api/v1/tv/1399/similar".to_string(),
            Reply::ok(json!({ "results": [] })),
        ),
    ]))
    .await;
    let client = mk_client(&seerr.base, "k").await;
    let detail = client.detail("tv", 1399).await.unwrap();

    assert_eq!(detail.title, "Game of Thrones");
    assert_eq!(detail.year.as_deref(), Some("2011"));
    assert_eq!(detail.runtime_mins, Some(57));
    assert_eq!(detail.status_text.as_deref(), Some("Returning Series"));
    assert_eq!(detail.media_status, Some(4));
    let seasons: Vec<_> = detail
        .seasons
        .iter()
        .map(|season| {
            (
                season.season_number,
                season.name.as_str(),
                season.episode_count,
                season.media_status,
                season.air_date.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        seasons,
        vec![
            (1, "Season 1", 10, Some(4), Some("2011-04-17")),
            (2, "Season 2", 10, Some(5), Some("2012-04-01")),
            (3, "Season 3", 10, Some(2), None),
        ]
    );
    // Unlinked viewer can browse, but cannot remove a request.
    assert_eq!(detail.requests.len(), 1);
    assert_eq!(detail.requests[0].seasons, vec![1]);
    assert!(!detail.requests[0].can_remove);
    assert_eq!(detail.similar.len(), 0);
}

#[tokio::test]
async fn detail_tolerates_absent_media_info_and_sparse_fields() {
    let seerr = stub(table(vec![
        (
            "GET /api/v1/user".to_string(),
            Reply::ok(users_payload(vec![], 1, 1, 0)),
        ),
        (
            "GET /api/v1/movie/42".to_string(),
            Reply::ok(json!({
                "id": 42,
                "mediaType": "movie",
                "title": "Sparse",
                "mediaInfo": null
            })),
        ),
        (
            "GET /api/v1/movie/42/similar".to_string(),
            Reply::text(500, "similar unavailable"),
        ),
    ]))
    .await;
    let client = mk_client(&seerr.base, "k").await;
    let detail = client.detail("movie", 42).await.unwrap();
    assert_eq!(detail.id, 42);
    assert_eq!(detail.title, "Sparse");
    assert_eq!(detail.media_status, None);
    assert!(detail.seasons.is_empty());
    assert!(detail.requests.is_empty());
    assert!(detail.similar.is_empty());
    assert_eq!(detail.download_progress, None);
    assert!(detail.genres.is_empty());
    assert!(detail.cast.is_empty());
    assert!(detail.directors.is_empty());
    assert!(detail.year.is_none());
    assert!(detail.runtime_mins.is_none());
    assert!(detail.poster_path.is_none());
    assert!(detail.status_text.is_none());
}

#[tokio::test]
async fn detail_similar_failure_is_isolated_but_auth_and_main_failures_are_not() {
    let main = movie_detail_fixture(603, Some(2), vec![]);

    // Similar 500 and malformed responses leave similar empty.
    for similar in [
        Reply::text(500, "similar down"),
        Reply::text(200, "not json"),
        Reply::ok(json!({ "results": "bad" })),
    ] {
        let seerr = stub(table(vec![
            (
                "GET /api/v1/user".to_string(),
                Reply::ok(users_payload(vec![], 1, 1, 0)),
            ),
            ("GET /api/v1/movie/603".to_string(), Reply::ok(main.clone())),
            ("GET /api/v1/movie/603/similar".to_string(), similar),
        ]))
        .await;
        let client = mk_client(&seerr.base, "k").await;
        let detail = client.detail("movie", 603).await.unwrap();
        assert!(detail.similar.is_empty());
        assert_eq!(detail.id, 603);
    }

    // Similar auth failure is not swallowed.
    let seerr = stub(table(vec![
        (
            "GET /api/v1/user".to_string(),
            Reply::ok(users_payload(vec![], 1, 1, 0)),
        ),
        ("GET /api/v1/movie/603".to_string(), Reply::ok(main.clone())),
        (
            "GET /api/v1/movie/603/similar".to_string(),
            Reply::empty(401),
        ),
    ]))
    .await;
    let client = mk_client(&seerr.base, "k").await;
    assert_eq!(
        client.detail("movie", 603).await.unwrap_err(),
        SeerrError::Unauthorized
    );

    // Main failures are surfaced.
    for (reply, expected) in [
        (Reply::empty(404), SeerrError::NotFound),
        (Reply::text(500, "boom"), SeerrError::Upstream(500)),
        (Reply::text(200, "not json"), SeerrError::InvalidResponse),
        (Reply::empty(401), SeerrError::Unauthorized),
    ] {
        let seerr = stub(table(vec![
            (
                "GET /api/v1/user".to_string(),
                Reply::ok(users_payload(vec![], 1, 1, 0)),
            ),
            ("GET /api/v1/movie/603".to_string(), reply),
            (
                "GET /api/v1/movie/603/similar".to_string(),
                Reply::ok(json!({ "results": [] })),
            ),
        ]))
        .await;
        let client = mk_client(&seerr.base, "k").await;
        assert_eq!(client.detail("movie", 603).await.unwrap_err(), expected);
    }
}

#[tokio::test]
async fn detail_validates_input_and_rejects_identity_mismatches() {
    let seerr = stub(table(vec![
        (
            "GET /api/v1/user".to_string(),
            Reply::ok(users_payload(vec![], 1, 1, 0)),
        ),
        (
            "GET /api/v1/movie/603".to_string(),
            Reply::ok(movie_detail_fixture(603, None, vec![])),
        ),
        (
            "GET /api/v1/movie/603/similar".to_string(),
            Reply::ok(json!({ "results": [] })),
        ),
    ]))
    .await;
    let client = mk_client(&seerr.base, "k").await;
    for bad_kind in ["", "person", "Movie", "tv ", "movie/../tv", "TV"] {
        assert_eq!(
            client.detail(bad_kind, 603).await.unwrap_err(),
            SeerrError::InvalidInput,
            "{bad_kind}"
        );
    }
    for bad_id in [0, -1, i64::MIN] {
        assert_eq!(
            client.detail("movie", bad_id).await.unwrap_err(),
            SeerrError::InvalidInput,
            "{bad_id}"
        );
    }
    assert!(
        seerr.requests().is_empty(),
        "invalid input must not hit network"
    );

    let wrong_kind = {
        let mut value = movie_detail_fixture(603, None, vec![]);
        value["mediaType"] = json!("tv");
        value["name"] = value["title"].take();
        value
    };
    let wrong_tmdb = {
        let mut value = movie_detail_fixture(603, None, vec![]);
        value["mediaInfo"]["tmdbId"] = json!(999);
        value
    };
    let missing_id = json!({ "mediaType": "movie", "title": "No id" });
    for (label, payload) in [
        ("wrong id", movie_detail_fixture(604, None, vec![])),
        ("wrong kind", wrong_kind),
        ("wrong tmdb id", wrong_tmdb),
        ("missing id", missing_id),
    ] {
        let seerr = stub(table(vec![
            (
                "GET /api/v1/user".to_string(),
                Reply::ok(users_payload(vec![], 1, 1, 0)),
            ),
            ("GET /api/v1/movie/603".to_string(), Reply::ok(payload)),
            (
                "GET /api/v1/movie/603/similar".to_string(),
                Reply::ok(json!({ "results": [] })),
            ),
        ]))
        .await;
        let client = mk_client(&seerr.base, "k").await;
        assert_eq!(
            client.detail("movie", 603).await.unwrap_err(),
            SeerrError::InvalidResponse,
            "{label}"
        );
    }
}

#[tokio::test]
async fn detail_progress_is_finite_percent_or_absent() {
    let cases: Vec<(Value, Option<f64>)> = vec![
        (json!({ "size": 1000.0, "sizeLeft": 250.0 }), Some(75.0)),
        (json!({ "size": 500.0, "sizeLeft": 0.0 }), Some(100.0)),
        (json!({ "size": 500.0, "sizeLeft": 900.0 }), Some(0.0)),
        (
            json!([
                { "size": 800.0, "sizeLeft": 200.0 },
                { "size": 200.0, "sizeLeft": 0.0 }
            ]),
            Some(80.0),
        ),
        (json!({ "progressPercent": 42.5 }), Some(42.5)),
        (json!({ "progress": 0.25 }), Some(25.0)),
        (json!({ "progress": 80.0 }), Some(80.0)),
        (json!({ "progressPercent": 140.0 }), Some(100.0)),
        (json!({ "progressPercent": -3.0 }), Some(0.0)),
        (json!([]), None),
        (Value::Null, None),
        (json!({ "unexpected": true }), None),
        (json!("50"), None),
        (json!({ "size": 0.0, "sizeLeft": 0.0 }), None),
    ];
    for (download, expected) in cases {
        let mut main = movie_detail_fixture(603, None, vec![]);
        if download.is_null() {
            main["mediaInfo"]
                .as_object_mut()
                .unwrap()
                .remove("downloadStatus");
        } else {
            main["mediaInfo"]["downloadStatus"] = download.clone();
        }
        let seerr = stub(table(vec![
            (
                "GET /api/v1/user".to_string(),
                Reply::ok(users_payload(vec![], 1, 1, 0)),
            ),
            ("GET /api/v1/movie/603".to_string(), Reply::ok(main)),
            (
                "GET /api/v1/movie/603/similar".to_string(),
                Reply::ok(json!({ "results": [] })),
            ),
        ]))
        .await;
        let client = mk_client(&seerr.base, "k").await;
        let detail = client.detail("movie", 603).await.unwrap();
        assert_eq!(detail.download_progress, expected, "{download}");
    }
}

// ---- request listing and metadata enrichment -----------------------------

#[tokio::test]
async fn list_requests_maps_rows_and_enriches_sparse_metadata_without_internal_ids() {
    let mut complete = request_row(
        101,
        "movie",
        603,
        9000,
        1,
        Some(2),
        Some(1),
        "tetraslam",
        &[0],
    );
    complete["media"]["title"] = json!("The Matrix");
    complete["media"]["releaseDate"] = json!("1999-03-31");
    complete["media"]["posterPath"] = json!("/matrix.jpg");
    complete["media"]["jellyfinMediaId"] = json!("jf-item-603");
    complete["media"]["downloadStatus"] = json!({ "size": 1000.0, "sizeLeft": 400.0 });
    let sparse_tv_1 = request_row(102, "tv", 42, 9100, 2, None, Some(2), "bob", &[2, 1]);
    let sparse_tv_2 = request_row(103, "tv", 42, 9101, 1, Some(3), Some(1), "tetraslam", &[]);
    let failing_movie = request_row(
        104,
        "movie",
        99,
        9200,
        1,
        Some(1),
        Some(1),
        "tetraslam",
        &[],
    );

    let table_response = json!({
        "pageInfo": { "pages": 1, "results": 4, "page": 1 },
        "results": [complete, sparse_tv_1, sparse_tv_2, failing_movie]
    });
    let seerr = stub(table(vec![
        (
            "GET /api/v1/user".to_string(),
            Reply::ok(users_payload(
                vec![user_fixture(1, "tetraslam", ACCOUNT)],
                1,
                1,
                1,
            )),
        ),
        ("GET /api/v1/request".to_string(), Reply::ok(table_response)),
        (
            "GET /api/v1/tv/42".to_string(),
            Reply::ok(json!({
                "id": 42,
                "mediaType": "tv",
                "name": "Sparse Show",
                "firstAirDate": "2020-02-02",
                "posterPath": "/sparse.jpg",
                "mediaInfo": { "tmdbId": 42 }
            })),
        ),
        (
            "GET /api/v1/movie/99".to_string(),
            Reply::text(500, "metadata down"),
        ),
    ]))
    .await;
    let client = mk_client(&seerr.base, "k").await;
    let rows = client.list_requests("all", 40).await.unwrap();
    assert_eq!(rows.len(), 4);

    let complete = &rows[0];
    assert_eq!(complete.id, 101);
    assert_eq!(complete.media_type, "movie");
    assert_eq!(complete.tmdb_id, 603);
    assert_eq!(complete.title, "The Matrix");
    assert_eq!(complete.year.as_deref(), Some("1999"));
    assert_eq!(
        complete.poster_path.as_deref(),
        Some(format!("{IMAGE_ORIGIN}w342/matrix.jpg").as_str())
    );
    assert_eq!(complete.request_status, 1);
    assert_eq!(complete.media_status, Some(2));
    assert_eq!(complete.requested_by.as_deref(), Some("tetraslam"));
    assert_eq!(complete.requested_by_id, Some(1));
    assert_eq!(
        complete.created_at.as_deref(),
        Some("2026-12-01T12:00:00.000Z")
    );
    assert!(
        complete.seasons.is_empty(),
        "special season 0 must be dropped"
    );
    assert_eq!(complete.jellyfin_media_id.as_deref(), Some("jf-item-603"));
    assert_eq!(complete.download_progress, Some(60.0));
    assert!(complete.can_remove);

    for row in &rows[1..3] {
        assert_eq!(row.media_type, "tv");
        assert_eq!(row.tmdb_id, 42);
        assert_eq!(row.title, "Sparse Show");
        assert_eq!(row.year.as_deref(), Some("2020"));
        assert_eq!(
            row.poster_path.as_deref(),
            Some(format!("{IMAGE_ORIGIN}w342/sparse.jpg").as_str())
        );
    }
    assert_eq!(rows[1].id, 102);
    assert_eq!(rows[1].request_status, 2);
    assert_eq!(rows[1].media_status, None);
    assert_eq!(rows[1].requested_by.as_deref(), Some("bob"));
    assert_eq!(rows[1].requested_by_id, Some(2));
    assert_eq!(rows[1].seasons, vec![1, 2]);
    assert!(!rows[1].can_remove);
    assert_eq!(rows[2].id, 103);
    assert_eq!(rows[2].request_status, 1);
    assert_eq!(rows[2].media_status, Some(3));
    assert!(rows[2].seasons.is_empty());
    assert!(rows[2].can_remove);

    let fallback = &rows[3];
    assert_eq!(fallback.id, 104);
    assert_eq!(fallback.tmdb_id, 99);
    assert_eq!(fallback.title, "Movie #99");
    assert!(fallback.year.is_none());
    assert!(fallback.poster_path.is_none());
    assert_eq!(fallback.media_status, Some(1));
    assert!(fallback.can_remove);

    let reqs = seerr.requests();
    assert_eq!(reqs.len(), 4);
    let list = reqs
        .iter()
        .find(|req| req.path() == "/api/v1/request")
        .unwrap();
    let query = list.query_map();
    assert_eq!(query.get("take").map(String::as_str), Some("40"));
    assert_eq!(query.get("sort").map(String::as_str), Some("added"));
    assert_eq!(query.get("filter").map(String::as_str), Some("all"));
    assert_eq!(list.method, "GET");
    assert_eq!(seerr.count_path("/api/v1/tv/42"), 1, "dedupe typed lookups");
    assert_eq!(seerr.count_path("/api/v1/movie/99"), 1);
    assert_eq!(
        reqs.iter()
            .filter(|req| req.path().ends_with("/similar"))
            .count(),
        0,
        "metadata enrichment must not recurse into similar"
    );
    assert!(
        reqs.iter()
            .all(|req| !req.path().contains("9000") && !req.path().contains("9100")),
        "internal media ids must never be used as TMDB ids"
    );
    for req in &reqs {
        assert_eq!(req.header("x-api-key"), Some("k"));
    }
}

#[tokio::test]
async fn list_requests_validates_filter_and_take() {
    let seerr = stub(table(vec![
        (
            "GET /api/v1/user".to_string(),
            Reply::ok(users_payload(vec![], 1, 1, 0)),
        ),
        (
            "GET /api/v1/request".to_string(),
            Reply::ok(json!({ "results": [] })),
        ),
    ]))
    .await;
    let client = mk_client(&seerr.base, "k").await;
    for filter in ["", "mine", "ALL", "pending ", "available,pending", "1"] {
        assert_eq!(
            client.list_requests(filter, 10).await.unwrap_err(),
            SeerrError::InvalidInput,
            "{filter}"
        );
    }
    for take in [0, 201, 1000] {
        assert_eq!(
            client.list_requests("all", take).await.unwrap_err(),
            SeerrError::InvalidInput,
            "{take}"
        );
    }
    assert!(seerr.requests().is_empty());

    for (filter, take) in [
        ("all", 1),
        ("pending", 200),
        ("approved", 50),
        ("processing", 25),
        ("available", 10),
    ] {
        assert!(client.list_requests(filter, take).await.unwrap().is_empty());
    }
    let reqs = seerr.requests();
    let lists: Vec<_> = reqs
        .iter()
        .filter(|req| req.path() == "/api/v1/request")
        .collect();
    assert_eq!(lists.len(), 5);
    assert_eq!(
        lists[0].query_map().get("take").map(String::as_str),
        Some("1")
    );
    assert_eq!(
        lists[0].query_map().get("filter").map(String::as_str),
        Some("all")
    );
    assert_eq!(
        lists[1].query_map().get("take").map(String::as_str),
        Some("50")
    );
    assert_eq!(
        lists[1].query_map().get("filter").map(String::as_str),
        Some("pending")
    );
    assert_eq!(seerr.count_path("/api/v1/user"), 1, "linked lookup cached");
}

#[tokio::test]
async fn list_requests_rejects_malformed_rows() {
    let cases = vec![
        json!({}),
        json!({ "results": "nope" }),
        json!({ "results": [{ "id": 1, "status": 1, "media": { "tmdbId": 5 } }] }),
        json!({ "results": [{ "id": 1, "status": 1, "type": "movie", "media": { "tmdbId": 0 } }] }),
        json!({ "results": [{ "id": 1, "status": 1, "type": "movie", "media": {} }] }),
        json!({ "results": [{ "id": 1, "type": "movie", "media": { "tmdbId": 5 } }] }),
        json!({ "results": [{ "id": 1, "status": 1, "type": "music", "media": { "tmdbId": 5 } }] }),
        json!({ "results": [{ "id": 1, "status": 1, "type": "movie", "media": { "tmdbId": 5, "status": "2" } }] }),
        json!({ "results": [{ "id": 1, "status": 1, "type": "movie", "media": { "tmdbId": 5, "status": 2 }, "seasons": "bad" }] }),
        json!({ "results": [{ "id": 0, "status": 1, "type": "movie", "media": { "tmdbId": 5, "status": 2 } }] }),
    ];
    for payload in cases {
        let seerr = stub(table(vec![
            (
                "GET /api/v1/user".to_string(),
                Reply::ok(users_payload(vec![], 1, 1, 0)),
            ),
            (
                "GET /api/v1/request".to_string(),
                Reply::ok(payload.clone()),
            ),
        ]))
        .await;
        let client = mk_client(&seerr.base, "k").await;
        assert_eq!(
            client.list_requests("all", 40).await.unwrap_err(),
            SeerrError::InvalidResponse,
            "{payload}"
        );
    }
}

#[tokio::test]
async fn request_history_paginates_and_enriches_every_row_with_bounded_concurrency() {
    let rows: Vec<Value> = (1..=61)
        .map(|id| {
            request_row(
                100 + id,
                "movie",
                id,
                9000 + id,
                1,
                Some(1),
                Some(if id <= 41 { 1 } else { 2 }),
                "owner",
                &[],
            )
        })
        .collect();
    let rows_handler = rows.clone();
    let in_flight = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let in_flight_h = in_flight.clone();
    let peak_h = peak.clone();
    let seerr = stub(move |req: Recorded| -> ReplyFuture {
        let route = req.route();
        let skip = req
            .query_value("skip")
            .map(|v| v.parse::<usize>().unwrap())
            .unwrap_or_default();
        let rows: Vec<_> = rows_handler.iter().skip(skip).take(50).cloned().collect();
        let in_flight = in_flight_h.clone();
        let peak = peak_h.clone();
        Box::pin(async move {
            match route.as_str() {
                "GET /api/v1/user" => Reply::ok(users_payload(
                    vec![user_fixture(1, "tetraslam", ACCOUNT)],
                    1,
                    1,
                    1,
                )),
                "GET /api/v1/request" => Reply::ok(json!({
                    "pageInfo": { "pages": 2, "results": 61, "page": skip/50 + 1 },
                    "results": rows
                })),
                other if other.starts_with("GET /api/v1/movie/") => {
                    let id: i64 = other.rsplit('/').next().unwrap().parse().unwrap();
                    let now = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(now, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    in_flight.fetch_sub(1, Ordering::SeqCst);
                    Reply::ok(json!({
                        "id": id,
                        "mediaType": "movie",
                        "title": format!("Movie {id}"),
                        "posterPath": format!("/{id}.jpg"),
                        "releaseDate": "2020-01-01",
                        "mediaInfo": { "tmdbId": id }
                    }))
                }
                _ => Reply::text(404, "no route"),
            }
        })
    })
    .await;
    let client = mk_client(&seerr.base, "k").await;
    let rows = client.list_requests("all", 200).await.unwrap();
    assert_eq!(rows.len(), 61);
    assert_eq!(
        rows.iter().filter(|r| r.requested_by_id == Some(1)).count(),
        41
    );
    let requests = seerr.requests();
    let pages: Vec<_> = requests
        .iter()
        .filter(|r| r.path() == "/api/v1/request")
        .collect();
    assert_eq!(pages.len(), 2);
    for (page, skip) in pages.iter().zip(["0", "50"]) {
        assert_eq!(page.query_value("take").as_deref(), Some("50"));
        assert_eq!(page.query_value("skip").as_deref(), Some(skip));
    }
    for (index, row) in rows.iter().enumerate() {
        let want = index as i64 + 1;
        assert_eq!(row.tmdb_id, want);
        assert_eq!(row.title, format!("Movie {want}"));
        assert_eq!(
            row.poster_path.as_ref().unwrap(),
            &format!("https://image.tmdb.org/t/p/w342/{want}.jpg")
        );
        assert_eq!(row.year.as_deref(), Some("2020"));
    }
    assert_eq!(
        seerr
            .requests()
            .iter()
            .filter(|req| req.path().starts_with("/api/v1/movie/"))
            .count(),
        61
    );
    assert!(
        peak.load(Ordering::SeqCst) <= 6,
        "metadata lookups must be bounded to 6 concurrent, peaked at {}",
        peak.load(Ordering::SeqCst)
    );
    assert!(
        peak.load(Ordering::SeqCst) >= 1,
        "metadata lookups should run concurrently"
    );
}

// ---- profiles and server defaults ---------------------------------------

#[tokio::test]
async fn list_profiles_projects_radarr_and_sonarr_without_service_keys() {
    let seerr = stub(table(vec![
        (
            "GET /api/v1/service/radarr".to_string(),
            Reply::ok(radarr_list_fixture()),
        ),
        (
            "GET /api/v1/service/radarr/0".to_string(),
            Reply::ok(radarr_detail_fixture()),
        ),
        (
            "GET /api/v1/service/sonarr".to_string(),
            Reply::ok(sonarr_list_fixture()),
        ),
        (
            "GET /api/v1/service/sonarr/0".to_string(),
            Reply::ok(sonarr_detail_fixture()),
        ),
    ]))
    .await;
    let client = mk_client(&seerr.base, "k").await;

    let movie = client.list_profiles("movie").await.unwrap();
    assert_eq!(movie.len(), 2);
    assert_eq!(
        (
            movie[0].server_id,
            movie[0].profile_id,
            movie[0].name.as_str(),
            movie[0].root_folder.as_deref(),
            movie[0].is_default,
            movie[0].is_4k,
        ),
        (
            0,
            8,
            "Standard",
            Some("/srv/media/library/movies"),
            true,
            false
        )
    );
    assert_eq!(
        (
            movie[1].server_id,
            movie[1].profile_id,
            movie[1].name.as_str(),
            movie[1].root_folder.as_deref(),
            movie[1].is_default,
            movie[1].is_4k,
        ),
        (
            0,
            9,
            "Cinema",
            Some("/srv/media/library/movies"),
            false,
            false
        )
    );
    let rendered = format!("{movie:?} {}", serde_json::to_string(&movie).unwrap());
    assert!(
        !rendered.contains(SENTINEL),
        "service key leaked: {rendered}"
    );

    let tv = client.list_profiles("tv").await.unwrap();
    assert_eq!(tv.len(), 2);
    assert_eq!(tv[0].profile_id, 8);
    assert_eq!(
        tv[0].root_folder.as_deref(),
        Some("/srv/media/library/shows")
    );
    assert!(tv[0].is_default);
    assert!(!tv[0].is_4k);
    assert!(!tv[1].is_default);

    assert_eq!(
        seerr.routes(),
        vec![
            "GET /api/v1/service/radarr",
            "GET /api/v1/service/radarr/0",
            "GET /api/v1/service/sonarr",
            "GET /api/v1/service/sonarr/0",
        ]
    );
    for req in seerr.requests() {
        assert_eq!(req.header("x-api-key"), Some("k"));
    }
}

#[tokio::test]
async fn list_profiles_handles_multiple_servers_4k_and_root_folder_fallbacks() {
    let list = json!([
        {
            "id": 0,
            "name": "Radarr",
            "isDefault": true,
            "is4k": false,
            "activeProfileId": 8,
            "activeDirectory": "/movies"
        },
        {
            "id": 1,
            "name": "Radarr 4K",
            "isDefault": true,
            "is4k": true,
            "activeDirectory": "/movies-4k-directory"
        },
        { "id": 2, "name": "Radarr Alt", "isDefault": false, "is4k": false, "activeProfileId": 8 }
    ]);
    let seerr = stub(table(vec![
        ("GET /api/v1/service/radarr".to_string(), Reply::ok(list)),
        (
            "GET /api/v1/service/radarr/0".to_string(),
            Reply::ok(json!({
                "server": { "id": 0, "isDefault": true, "is4k": false, "activeProfileId": 8 },
                "profiles": [{ "id": 8, "name": "Standard" }, { "id": 9, "name": "Cinema" }],
                "rootFolders": []
            })),
        ),
        (
            "GET /api/v1/service/radarr/1".to_string(),
            Reply::ok(json!({
                "server": { "id": 1, "isDefault": true, "is4k": true, "activeProfileName": "Cinema" },
                "profiles": [{ "id": 8, "name": "Standard" }, { "id": 9, "name": "Cinema" }],
                "rootFolders": [{ "id": 1, "path": "/movies-4k" }]
            })),
        ),
        (
            "GET /api/v1/service/radarr/2".to_string(),
            Reply::ok(json!({
                "server": { "id": 2, "activeProfileId": 8 },
                "profiles": [{ "id": 8, "name": "Standard" }],
                "rootFolders": [{ "path": "/a" }, { "path": "/b" }]
            })),
        ),
    ]))
    .await;
    let client = mk_client(&seerr.base, "k").await;
    let options = client.list_profiles("movie").await.unwrap();
    let summary: Vec<_> = options
        .iter()
        .map(|option| {
            (
                option.server_id,
                option.profile_id,
                option.name.as_str(),
                option.root_folder.as_deref(),
                option.is_default,
                option.is_4k,
            )
        })
        .collect();
    assert_eq!(
        summary,
        vec![
            (0, 8, "Standard", Some("/movies"), true, false),
            (0, 9, "Cinema", Some("/movies"), false, false),
            // 4K server stays selectable but is never marked the default.
            (1, 8, "Standard", Some("/movies-4k-directory"), false, true),
            (1, 9, "Cinema", Some("/movies-4k-directory"), false, true),
            // Multiple root folders are ambiguous and omitted.
            (2, 8, "Standard", None, false, false),
        ]
    );
}

#[tokio::test]
async fn list_profiles_marks_no_default_for_ambiguous_profile_name_and_uses_identity_fallback() {
    // Ambiguous activeProfileName: no option is default, no error.
    let seerr = stub(table(vec![
        (
            "GET /api/v1/service/radarr".to_string(),
            Reply::ok(json!([{
                "id": 0, "isDefault": true, "is4k": false, "activeProfileName": "Standard",
                "activeDirectory": "/movies"
            }])),
        ),
        (
            "GET /api/v1/service/radarr/0".to_string(),
            Reply::ok(json!({
                "server": { "id": 0, "isDefault": true, "activeProfileName": "Standard" },
                "profiles": [{ "id": 8, "name": "Standard" }, { "id": 9, "name": "Standard" }],
                "rootFolders": []
            })),
        ),
    ]))
    .await;
    let client = mk_client(&seerr.base, "k").await;
    let options = client.list_profiles("movie").await.unwrap();
    assert_eq!(options.len(), 2);
    assert!(options.iter().all(|option| !option.is_default));
    assert!(
        options
            .iter()
            .all(|option| option.root_folder.as_deref() == Some("/movies"))
    );

    // Detail with no profiles array falls back to active id + name from server.
    let seerr = stub(table(vec![
        (
            "GET /api/v1/service/radarr".to_string(),
            Reply::ok(json!([{ "id": 0, "isDefault": true, "is4k": false }])),
        ),
        (
            "GET /api/v1/service/radarr/0".to_string(),
            Reply::ok(json!({
                "server": {
                    "id": 0, "isDefault": true, "is4k": false,
                    "activeProfileId": 8, "activeProfileName": "Standard",
                    "activeDirectory": "/movies"
                },
                "rootFolders": []
            })),
        ),
    ]))
    .await;
    let client = mk_client(&seerr.base, "k").await;
    let options = client.list_profiles("movie").await.unwrap();
    assert_eq!(options.len(), 1);
    assert_eq!(options[0].profile_id, 8);
    assert_eq!(options[0].name, "Standard");
    assert!(options[0].is_default);
}

#[tokio::test]
async fn list_profiles_rejects_malformed_service_payloads() {
    let cases: Vec<(&str, Value, Value)> = vec![
        ("list not array", json!({ "servers": [] }), json!({})),
        (
            "server without id",
            json!([{ "name": "Radarr" }]),
            json!({}),
        ),
        ("negative server id", json!([{ "id": -1 }]), json!({})),
        (
            "duplicate server ids",
            json!([{ "id": 0, "activeProfileId": 8 }, { "id": 0, "activeProfileId": 8 }]),
            json!({ "server": { "id": 0, "activeProfileId": 8 }, "profiles": [{ "id": 8, "name": "Standard" }] }),
        ),
        (
            "detail server mismatch",
            json!([{ "id": 0, "activeProfileId": 8 }]),
            json!({ "server": { "id": 5, "activeProfileId": 8 }, "profiles": [{ "id": 8, "name": "Standard" }] }),
        ),
        (
            "duplicate profile ids",
            json!([{ "id": 0, "activeProfileId": 8 }]),
            json!({ "server": { "id": 0, "activeProfileId": 8 }, "profiles": [{ "id": 8, "name": "A" }, { "id": 8, "name": "B" }] }),
        ),
        (
            "profile without name",
            json!([{ "id": 0, "activeProfileId": 8 }]),
            json!({ "server": { "id": 0, "activeProfileId": 8 }, "profiles": [{ "id": 8 }] }),
        ),
        (
            "profile with zero id",
            json!([{ "id": 0, "activeProfileId": 8 }]),
            json!({ "server": { "id": 0, "activeProfileId": 8 }, "profiles": [{ "id": 0, "name": "Standard" }] }),
        ),
        (
            "profiles missing and no active identity",
            json!([{ "id": 0 }]),
            json!({ "server": { "id": 0 } }),
        ),
        (
            "profiles not array",
            json!([{ "id": 0, "activeProfileId": 8 }]),
            json!({ "server": { "id": 0, "activeProfileId": 8 }, "profiles": "Standard" }),
        ),
        (
            "profiles missing with name only",
            json!([{ "id": 0, "activeProfileName": "Standard" }]),
            json!({ "server": { "id": 0, "activeProfileName": "Standard" } }),
        ),
        (
            "server is4k wrong type",
            json!([{ "id": 0, "is4k": "yes", "activeProfileId": 8 }]),
            json!({}),
        ),
        (
            "detail not object or array",
            json!([{ "id": 0, "activeProfileId": 8 }]),
            json!("nope"),
        ),
        (
            "detail server not object",
            json!([{ "id": 0, "activeProfileId": 8 }]),
            json!({ "server": "x" }),
        ),
        (
            "root folder entry not object",
            json!([{ "id": 0, "activeProfileId": 8, "activeDirectory": "/movies" }]),
            json!({
                "server": { "id": 0, "activeProfileId": 8 },
                "profiles": [{ "id": 8, "name": "Standard" }],
                "rootFolders": ["/movies"]
            }),
        ),
    ];
    for (label, list, detail) in cases {
        let seerr = stub(table(vec![
            ("GET /api/v1/service/radarr".to_string(), Reply::ok(list)),
            (
                "GET /api/v1/service/radarr/0".to_string(),
                Reply::ok(detail),
            ),
        ]))
        .await;
        let client = mk_client(&seerr.base, "k").await;
        assert_eq!(
            client.list_profiles("movie").await.unwrap_err(),
            SeerrError::InvalidResponse,
            "{label}"
        );
    }
}

#[tokio::test]
async fn list_profiles_validates_media_type() {
    let seerr = stub(table(vec![("GET /never".to_string(), Reply::empty(404))])).await;
    let client = mk_client(&seerr.base, "k").await;
    for bad in ["", "person", "Movie", "tv ", "movies"] {
        assert_eq!(
            client.list_profiles(bad).await.unwrap_err(),
            SeerrError::InvalidInput,
            "{bad}"
        );
    }
    assert!(seerr.requests().is_empty());
}

// ---- create request ------------------------------------------------------

#[tokio::test]
async fn create_movie_request_sends_minimal_body_and_parses_summary() {
    let detail = movie_detail_fixture(603, None, vec![]);
    let summary = created_summary_fixture(101, 1, 1, "tetraslam", &[]);
    let seerr = create_stub(detail, Reply::ok(summary)).await;
    let client = mk_client(&seerr.base, "create-key").await;

    let out = client
        .create_request(&basic_movie_req(603), 1)
        .await
        .unwrap();
    assert_eq!(out.id, 101);
    assert_eq!(out.request_status, 1);
    assert_eq!(out.requested_by.as_deref(), Some("tetraslam"));
    assert_eq!(out.created_at.as_deref(), Some("2026-12-29T08:00:00.000Z"));
    assert!(out.seasons.is_empty());
    assert!(out.can_remove);

    let reqs = seerr.requests();
    let posts: Vec<_> = reqs.iter().filter(|req| req.method == "POST").collect();
    assert_eq!(posts.len(), 1);
    let post = posts[0];
    assert_eq!(post.route(), "POST /api/v1/request");
    assert_eq!(post.header("x-api-key"), Some("create-key"));
    assert_eq!(
        post.json(),
        json!({ "mediaType": "movie", "mediaId": 603, "userId": 1 })
    );
    assert_eq!(
        reqs.iter()
            .filter(|req| req.path().starts_with("/api/v1/service/"))
            .count(),
        0,
        "no overrides means no profile resolution and no server fields"
    );
    assert_eq!(seerr.count_path("/api/v1/user"), 1);
    assert_eq!(seerr.count_path("/api/v1/movie/603"), 1);
    assert_eq!(seerr.count_path("/api/v1/movie/603/similar"), 0);
    assert_eq!(reqs.len(), 3);
}

#[tokio::test]
async fn create_movie_allows_historical_declined_and_failed_requests() {
    let detail = movie_detail_fixture(
        603,
        None,
        vec![request_summary_fixture(1, 3, &[]).clone(), {
            let mut row = request_summary_fixture(2, 4, &[]);
            row["requestedBy"] = json!({ "id": 2, "displayName": "bob" });
            row
        }],
    );
    let seerr = create_stub(
        detail,
        Reply::ok(created_summary_fixture(102, 1, 1, "tetraslam", &[])),
    )
    .await;
    let client = mk_client(&seerr.base, "k").await;
    let out = client
        .create_request(&basic_movie_req(603), 1)
        .await
        .unwrap();
    assert_eq!(out.id, 102);
    assert_eq!(seerr.count("POST /api/v1/request"), 1);
}

#[tokio::test]
async fn create_movie_preflight_rejects_available_or_active_state_without_posting() {
    let cases: Vec<(&str, Value)> = vec![
        (
            "available on server",
            movie_detail_fixture(603, Some(5), vec![]),
        ),
        ("pending media", movie_detail_fixture(603, Some(2), vec![])),
        (
            "partially available media",
            movie_detail_fixture(603, Some(4), vec![]),
        ),
        (
            "pending approval request",
            movie_detail_fixture(603, None, vec![request_summary_fixture(1, 1, &[])]),
        ),
        (
            "approved request",
            movie_detail_fixture(603, None, vec![request_summary_fixture(1, 2, &[])]),
        ),
        (
            "unknown future request status",
            movie_detail_fixture(603, None, vec![request_summary_fixture(1, 9, &[])]),
        ),
        (
            "unknown future media status",
            movie_detail_fixture(603, Some(9), vec![]),
        ),
    ];
    for (label, detail) in cases {
        let seerr = create_stub(
            detail,
            Reply::ok(created_summary_fixture(103, 1, 1, "tetraslam", &[])),
        )
        .await;
        let client = mk_client(&seerr.base, "k").await;
        assert_eq!(
            client
                .create_request(&basic_movie_req(603), 1)
                .await
                .unwrap_err(),
            SeerrError::Conflict,
            "{label}"
        );
        assert_eq!(seerr.count("POST /api/v1/request"), 0, "{label}");
        assert_eq!(seerr.count_path("/api/v1/user"), 1, "{label}");
        assert_eq!(seerr.count_path("/api/v1/movie/603"), 1, "{label}");
    }
}

#[tokio::test]
async fn create_request_with_overrides_resolves_server_profile_and_root() {
    let detail = movie_detail_fixture(603, None, vec![]);
    let cases: Vec<(SeerrCreateRequest, Value, (&str, &str))> = vec![
        (
            SeerrCreateRequest {
                media_type: "movie".into(),
                tmdb_id: 603,
                seasons: None,
                server_id: Some(0),
                profile_id: Some(9),
                root_folder: Some("/srv/media/library/movies".into()),
            },
            json!({
                "mediaType": "movie", "mediaId": 603, "userId": 1,
                "serverId": 0, "profileId": 9, "rootFolder": "/srv/media/library/movies"
            }),
            ("GET /api/v1/service/radarr", "GET /api/v1/service/radarr/0"),
        ),
        (
            SeerrCreateRequest {
                media_type: "movie".into(),
                tmdb_id: 603,
                seasons: None,
                server_id: Some(0),
                profile_id: None,
                root_folder: None,
            },
            json!({
                "mediaType": "movie", "mediaId": 603, "userId": 1,
                "serverId": 0, "profileId": 8, "rootFolder": "/srv/media/library/movies"
            }),
            ("GET /api/v1/service/radarr", "GET /api/v1/service/radarr/0"),
        ),
        (
            SeerrCreateRequest {
                media_type: "movie".into(),
                tmdb_id: 603,
                seasons: None,
                server_id: None,
                profile_id: Some(9),
                root_folder: Some(" /srv/media/library/movies ".into()),
            },
            json!({
                "mediaType": "movie", "mediaId": 603, "userId": 1,
                "serverId": 0, "profileId": 9, "rootFolder": "/srv/media/library/movies"
            }),
            ("GET /api/v1/service/radarr", "GET /api/v1/service/radarr/0"),
        ),
    ];
    for (index, (req, expected_body, (list, detail_route))) in cases.into_iter().enumerate() {
        let seerr = create_stub(
            detail.clone(),
            Reply::ok(created_summary_fixture(110, 1, 1, "tetraslam", &[])),
        )
        .await;
        let client = mk_client(&seerr.base, "k").await;
        let out = client.create_request(&req, 1).await.unwrap();
        assert_eq!(out.id, 110, "case {index}");
        assert_eq!(seerr.count("POST /api/v1/request"), 1, "case {index}");
        let post = seerr
            .requests()
            .into_iter()
            .find(|r| r.route() == "POST /api/v1/request")
            .unwrap();
        assert_eq!(post.json(), expected_body, "case {index}");
        assert_eq!(seerr.count(list), 1, "case {index}");
        assert_eq!(seerr.count(detail_route), 1, "case {index}");
    }
}

#[tokio::test]
async fn create_request_rejects_mismatched_roots_and_unknown_selections_without_posting() {
    let detail = movie_detail_fixture(603, None, vec![]);
    let cases: Vec<(&str, SeerrCreateRequest, bool)> = vec![
        (
            "root does not match server",
            SeerrCreateRequest {
                media_type: "movie".into(),
                tmdb_id: 603,
                seasons: None,
                server_id: Some(0),
                profile_id: Some(8),
                root_folder: Some("/wrong/root".into()),
            },
            true,
        ),
        (
            "unknown server",
            SeerrCreateRequest {
                media_type: "movie".into(),
                tmdb_id: 603,
                seasons: None,
                server_id: Some(7),
                profile_id: Some(9),
                root_folder: None,
            },
            true,
        ),
        (
            "unknown profile",
            SeerrCreateRequest {
                media_type: "movie".into(),
                tmdb_id: 603,
                seasons: None,
                server_id: Some(0),
                profile_id: Some(77),
                root_folder: None,
            },
            true,
        ),
        (
            "mismatched server/profile pair",
            SeerrCreateRequest {
                media_type: "movie".into(),
                tmdb_id: 603,
                seasons: None,
                server_id: Some(1),
                profile_id: Some(8),
                root_folder: None,
            },
            true,
        ),
        (
            "blank root",
            SeerrCreateRequest {
                media_type: "movie".into(),
                tmdb_id: 603,
                seasons: None,
                server_id: Some(0),
                profile_id: Some(8),
                root_folder: Some("   ".into()),
            },
            false,
        ),
        (
            "negative server id",
            SeerrCreateRequest {
                media_type: "movie".into(),
                tmdb_id: 603,
                seasons: None,
                server_id: Some(-1),
                profile_id: None,
                root_folder: None,
            },
            false,
        ),
        (
            "zero profile id",
            SeerrCreateRequest {
                media_type: "movie".into(),
                tmdb_id: 603,
                seasons: None,
                server_id: None,
                profile_id: Some(0),
                root_folder: None,
            },
            false,
        ),
    ];
    for (label, req, hits_network) in cases {
        let seerr = create_stub(
            detail.clone(),
            Reply::ok(created_summary_fixture(111, 1, 1, "tetraslam", &[])),
        )
        .await;
        let client = mk_client(&seerr.base, "k").await;
        assert_eq!(
            client.create_request(&req, 1).await.unwrap_err(),
            SeerrError::InvalidInput,
            "{label}"
        );
        assert_eq!(seerr.count("POST /api/v1/request"), 0, "{label}");
        if hits_network {
            assert_eq!(seerr.count_path("/api/v1/user"), 1, "{label}");
            assert_eq!(seerr.count_path("/api/v1/movie/603"), 1, "{label}");
        } else {
            assert!(seerr.requests().is_empty(), "{label}");
        }
    }
}

#[tokio::test]
async fn create_request_requires_linked_owner_matching_bound_account() {
    let detail = movie_detail_fixture(603, None, vec![]);
    let req = basic_movie_req(603);

    // Linked Seerr user id differs from the submitted id.
    let seerr = create_stub(
        detail.clone(),
        Reply::ok(created_summary_fixture(1, 1, 1, "u", &[])),
    )
    .await;
    let client = mk_client(&seerr.base, "k").await;
    assert_eq!(
        client.create_request(&req, 2).await.unwrap_err(),
        SeerrError::Forbidden
    );
    assert_eq!(seerr.routes(), vec!["GET /api/v1/user"]);

    // Unlinked Jellyfin account never reaches detail or POST.
    let seerr = stub(table(vec![
        (
            "GET /api/v1/user".to_string(),
            Reply::ok(users_payload(
                vec![user_fixture(1, "tetraslam", OTHER)],
                1,
                1,
                1,
            )),
        ),
        (
            "POST /api/v1/request".to_string(),
            Reply::text(500, "must not post"),
        ),
    ]))
    .await;
    let client = mk_client(&seerr.base, "k").await;
    assert_eq!(
        client.create_request(&req, 1).await.unwrap_err(),
        SeerrError::Unlinked
    );
    assert_eq!(seerr.routes(), vec!["GET /api/v1/user"]);

    // Input validation happens before any network call.
    let seerr = create_stub(
        detail,
        Reply::ok(created_summary_fixture(1, 1, 1, "u", &[])),
    )
    .await;
    let client = mk_client(&seerr.base, "k").await;
    for owner in [0, -5] {
        assert_eq!(
            client.create_request(&req, owner).await.unwrap_err(),
            SeerrError::InvalidInput,
            "{owner}"
        );
    }
    for bad in [
        SeerrCreateRequest {
            tmdb_id: 0,
            ..basic_movie_req(0)
        },
        SeerrCreateRequest {
            media_type: "person".into(),
            ..basic_movie_req(603)
        },
        SeerrCreateRequest {
            media_type: "Movie".into(),
            ..basic_movie_req(603)
        },
        SeerrCreateRequest {
            seasons: Some(vec![1]),
            ..basic_movie_req(603)
        },
        SeerrCreateRequest {
            seasons: Some(vec![]),
            ..basic_tv_req(1399, None)
        },
        SeerrCreateRequest {
            seasons: Some(vec![0]),
            ..basic_tv_req(1399, None)
        },
        SeerrCreateRequest {
            seasons: Some(vec![-1]),
            ..basic_tv_req(1399, None)
        },
        SeerrCreateRequest {
            seasons: Some(vec![1, 1]),
            ..basic_tv_req(1399, None)
        },
    ] {
        assert_eq!(
            client.create_request(&bad, 1).await.unwrap_err(),
            SeerrError::InvalidInput,
            "{bad:?}"
        );
    }
    assert!(seerr.requests().is_empty());
}

#[tokio::test]
async fn create_tv_request_plans_eligible_seasons_from_fresh_detail() {
    let detail = tv_detail_with_seasons(
        1399,
        &[
            (0, Some(5)),
            (1, Some(5)),
            (2, Some(2)),
            (3, Some(1)),
            (4, Some(4)),
            (5, None),
        ],
        vec![
            // Active request covers season 5 (status unknown on detail).
            request_summary_fixture(60, 2, &[5]),
            // Historical declined request does not cover season 3.
            request_summary_fixture(61, 3, &[3]),
        ],
    );
    let post = json!({
        "id": 200,
        "status": 1,
        "createdAt": "2026-12-29T08:00:00.000Z",
        "requestedBy": { "id": 1, "displayName": "tetraslam" },
        "seasons": [{ "seasonNumber": 4 }, { "seasonNumber": 3 }],
        "media": { "id": 1, "mediaType": "tv", "tmdbId": 1399, "status": 2 }
    });
    let seerr = create_stub(detail, Reply::ok(post)).await;
    let client = mk_client(&seerr.base, "k").await;

    let out = client
        .create_request(&basic_tv_req(1399, None), 1)
        .await
        .unwrap();
    assert_eq!(out.id, 200);
    assert_eq!(out.request_status, 1);
    assert_eq!(out.seasons, vec![3, 4]);
    assert!(out.can_remove);

    let post = seerr
        .requests()
        .into_iter()
        .find(|req| req.route() == "POST /api/v1/request")
        .unwrap();
    assert_eq!(
        post.json(),
        json!({ "mediaType": "tv", "mediaId": 1399, "userId": 1, "seasons": [3, 4] })
    );
    assert_eq!(seerr.count("POST /api/v1/request"), 1);
    assert_eq!(seerr.count_path("/api/v1/tv/1399"), 1);
    assert_eq!(seerr.count_path("/api/v1/user"), 1);
}

#[tokio::test]
async fn create_tv_request_explicit_seasons_validate_against_fresh_detail() {
    let base_detail = tv_detail_with_seasons(
        1399,
        &[
            (0, Some(5)),
            (1, Some(5)),
            (2, Some(2)),
            (3, Some(1)),
            (4, Some(4)),
            (5, None),
        ],
        vec![request_summary_fixture(60, 2, &[5])],
    );

    async fn attempt(
        detail: Value,
        seasons: Option<Vec<i32>>,
    ) -> (Result<SeerrRequestSummary, SeerrError>, Stub) {
        let mut summary = created_summary_fixture(
            201,
            1,
            1,
            "tetraslam",
            seasons.as_deref().unwrap_or(&[3, 4]),
        );
        summary["media"]["tmdbId"] = json!(1399);
        summary["media"]["mediaType"] = json!("tv");
        let seerr = create_stub(detail, Reply::ok(summary)).await;
        let client = mk_client(&seerr.base, "k").await;
        let result = client.create_request(&basic_tv_req(1399, seasons), 1).await;
        (result, seerr)
    }

    // Explicit eligible seasons are sorted and sent.
    let (result, seerr) = attempt(base_detail.clone(), Some(vec![4, 3])).await;
    let out = result.unwrap();
    assert_eq!(out.seasons, vec![3, 4]);
    let post = seerr
        .requests()
        .into_iter()
        .find(|req| req.route() == "POST /api/v1/request")
        .unwrap();
    assert_eq!(
        post.json(),
        json!({ "mediaType": "tv", "mediaId": 1399, "userId": 1, "seasons": [3, 4] })
    );

    let (result, seerr) = attempt(base_detail.clone(), Some(vec![4])).await;
    assert!(result.is_ok());
    assert_eq!(seerr.count("POST /api/v1/request"), 1);

    // Covered, available, or pending seasons conflict (stale UI choice).
    for seasons in [vec![1], vec![2], vec![5], vec![1, 3]] {
        let (result, seerr) = attempt(base_detail.clone(), Some(seasons.clone())).await;
        assert_eq!(result.unwrap_err(), SeerrError::Conflict, "{seasons:?}");
        assert_eq!(seerr.count("POST /api/v1/request"), 0, "{seasons:?}");
        assert_eq!(seerr.count_path("/api/v1/tv/1399"), 1, "{seasons:?}");
    }

    // Nonexistent seasons are invalid input.
    for seasons in [vec![6], vec![99], vec![3, 6]] {
        let (result, seerr) = attempt(base_detail.clone(), Some(seasons.clone())).await;
        assert_eq!(result.unwrap_err(), SeerrError::InvalidInput, "{seasons:?}");
        assert_eq!(seerr.count("POST /api/v1/request"), 0, "{seasons:?}");
    }

    // Unknown coverage from a future request status blocks all seasons.
    let unknown_status_detail = tv_detail_with_seasons(
        1399,
        &[(1, Some(1)), (2, Some(1))],
        vec![request_summary_fixture(62, 9, &[1])],
    );
    for seasons in [None, Some(vec![2])] {
        let (result, seerr) = attempt(unknown_status_detail.clone(), seasons.clone()).await;
        assert_eq!(result.unwrap_err(), SeerrError::Conflict, "{seasons:?}");
        assert_eq!(seerr.count("POST /api/v1/request"), 0, "{seasons:?}");
    }

    // Active request with no seasons listed has unknown coverage.
    let empty_coverage_detail = tv_detail_with_seasons(
        1399,
        &[(1, Some(1)), (2, Some(1))],
        vec![request_summary_fixture(63, 1, &[])],
    );
    for seasons in [None, Some(vec![1])] {
        let (result, seerr) = attempt(empty_coverage_detail.clone(), seasons.clone()).await;
        assert_eq!(result.unwrap_err(), SeerrError::Conflict, "{seasons:?}");
        assert_eq!(seerr.count("POST /api/v1/request"), 0, "{seasons:?}");
    }

    // No eligible regular seasons left: conflict, no POST.
    let all_available =
        tv_detail_with_seasons(1399, &[(0, Some(5)), (1, Some(5)), (2, Some(5))], vec![]);
    let (result, seerr) = attempt(all_available, None).await;
    assert_eq!(result.unwrap_err(), SeerrError::Conflict);
    assert_eq!(seerr.count("POST /api/v1/request"), 0);

    // Specials alone never produce an eligible season.
    let specials_only = tv_detail_with_seasons(1399, &[(0, Some(4))], vec![]);
    let (result, seerr) = attempt(specials_only, None).await;
    assert_eq!(result.unwrap_err(), SeerrError::Conflict);
    assert_eq!(seerr.count("POST /api/v1/request"), 0);

    // Duplicate season metadata is malformed upstream.
    let duplicate_metadata =
        tv_detail_with_seasons(1399, &[(1, Some(1)), (1, Some(5)), (2, Some(1))], vec![]);
    let (result, seerr) = attempt(duplicate_metadata, None).await;
    assert_eq!(result.unwrap_err(), SeerrError::InvalidResponse);
    assert_eq!(seerr.count("POST /api/v1/request"), 0);
}

#[tokio::test]
async fn create_response_forms_map_conflict_unknown_outcome_and_no_retry() {
    let detail = movie_detail_fixture(603, None, vec![]);
    let summary = created_summary_fixture(105, 1, 1, "tetraslam", &[]);
    let req = basic_movie_req(603);

    // Accepted outcomes.
    for (label, reply, expected_id) in [
        ("single object", Reply::ok(summary.clone()), 105),
        ("singleton array", Reply::ok(json!([summary.clone()])), 105),
    ] {
        let seerr = create_stub(detail.clone(), reply).await;
        let client = mk_client(&seerr.base, "k").await;
        let out = client.create_request(&req, 1).await.unwrap();
        assert_eq!(out.id, expected_id, "{label}");
        assert_eq!(seerr.count("POST /api/v1/request"), 1, "{label}");
    }

    // Conflict / no-op responses.
    for (label, reply) in [
        ("202 accepted no-op", Reply::json(202, summary.clone())),
        ("empty array", Reply::ok(json!([]))),
        (
            "duplicate message",
            Reply::ok(json!({ "message": "Request already exists" })),
        ),
        (
            "duplicate code",
            Reply::ok(json!({ "code": "duplicate", "message": "dup" })),
        ),
        (
            "numeric conflict status",
            Reply::ok(json!({ "status": 409, "message": "already requested" })),
        ),
        (
            "no eligible seasons",
            Reply::ok(json!({ "error": "no eligible seasons available" })),
        ),
        ("409 status", Reply::text(409, "conflict")),
    ] {
        let seerr = create_stub(detail.clone(), reply).await;
        let client = mk_client(&seerr.base, "k").await;
        assert_eq!(
            client.create_request(&req, 1).await.unwrap_err(),
            SeerrError::Conflict,
            "{label}"
        );
        assert_eq!(
            seerr.count("POST /api/v1/request"),
            1,
            "no retry on conflict: {label}"
        );
    }

    // Ambiguous/malformed success: outcome unknown, surfaced as invalid response and never retried.
    for (label, reply) in [
        ("truncated", Reply::text(200, "{\"id\":")),
        ("empty object", Reply::ok(json!({}))),
        ("non-json", Reply::text(200, "created")),
        ("stray scalar", Reply::ok(json!("created"))),
        (
            "two-element array",
            Reply::ok(json!([summary.clone(), summary.clone()])),
        ),
        ("zero id", Reply::ok(json!({ "id": 0, "status": 1 }))),
        ("missing status", Reply::ok(json!({ "id": 5 }))),
        (
            "unknown error object",
            Reply::ok(json!({ "message": "something odd" })),
        ),
        (
            "blank season list echo",
            Reply::ok(json!({
                "id": 5, "status": 1, "seasons": "all"
            })),
        ),
    ] {
        let seerr = create_stub(detail.clone(), reply).await;
        let client = mk_client(&seerr.base, "k").await;
        assert_eq!(
            client.create_request(&req, 1).await.unwrap_err(),
            SeerrError::InvalidResponse,
            "{label}"
        );
        assert_eq!(
            seerr.count("POST /api/v1/request"),
            1,
            "ambiguous write must not retry: {label}"
        );
    }

    // HTTP error mapping on the write, body never echoed.
    for (status, expected) in [
        (400u16, SeerrError::Upstream(400)),
        (401, SeerrError::Unauthorized),
        (403, SeerrError::Forbidden),
        (404, SeerrError::NotFound),
        (409, SeerrError::Conflict),
        (500, SeerrError::Upstream(500)),
        (502, SeerrError::Upstream(502)),
    ] {
        let seerr = create_stub(
            detail.clone(),
            Reply::text(status, format!("{SENTINEL} rejected")),
        )
        .await;
        let client = mk_client(&seerr.base, "k").await;
        let err = client.create_request(&req, 1).await.unwrap_err();
        assert_eq!(err, expected, "status {status}");
        assert!(!err.to_string().contains(SENTINEL));
        assert_eq!(seerr.count("POST /api/v1/request"), 1, "status {status}");
    }
}

#[tokio::test]
async fn create_request_timeout_after_commit_does_not_retry() {
    let detail = movie_detail_fixture(603, None, vec![]);
    let seerr = stub(move |req: Recorded| -> ReplyFuture {
        let detail = detail.clone();
        Box::pin(async move {
            match req.route().as_str() {
                "GET /api/v1/user" => Reply::ok(users_payload(
                    vec![user_fixture(1, "tetraslam", ACCOUNT)],
                    1,
                    1,
                    1,
                )),
                "GET /api/v1/movie/603" => Reply::ok(detail),
                "POST /api/v1/request" => {
                    tokio::time::sleep(Duration::from_secs(11)).await;
                    Reply::ok(json!({ "id": 1, "status": 1 }))
                }
                _ => Reply::text(404, "no route"),
            }
        })
    })
    .await;
    let client = mk_client(&seerr.base, SENTINEL).await;
    let started = Instant::now();
    let err = client
        .create_request(&basic_movie_req(603), 1)
        .await
        .unwrap_err();
    assert_eq!(err, SeerrError::Timeout);
    assert!(started.elapsed() >= Duration::from_secs(9));
    assert_eq!(
        seerr.count("POST /api/v1/request"),
        1,
        "timeout after commit is ambiguous and must not be retried"
    );
    assert_eq!(seerr.requests().len(), 3);
    assert!(!format!("{err} {err:?}").contains(SENTINEL));
}

// ---- delete request ------------------------------------------------------

#[tokio::test]
async fn delete_request_removes_own_pending_request_and_accepts_empty_204() {
    let mine = request_row(
        101,
        "movie",
        603,
        9000,
        1,
        Some(2),
        Some(1),
        "tetraslam",
        &[],
    );
    let seerr = stub(table(vec![
        (
            "GET /api/v1/user".to_string(),
            Reply::ok(users_payload(
                vec![user_fixture(1, "tetraslam", ACCOUNT)],
                1,
                1,
                1,
            )),
        ),
        (
            "GET /api/v1/request".to_string(),
            Reply::ok(json!({ "results": [mine] })),
        ),
        ("DELETE /api/v1/request/101".to_string(), Reply::empty(204)),
    ]))
    .await;
    let client = mk_client(&seerr.base, "k").await;
    client.delete_request(101).await.unwrap();

    let reqs = seerr.requests();
    assert_eq!(reqs.len(), 3);
    assert_eq!(reqs[0].route(), "GET /api/v1/user");
    let list = reqs
        .iter()
        .find(|req| req.route() == "GET /api/v1/request")
        .unwrap();
    let query = list.query_map();
    assert_eq!(query.get("take").map(String::as_str), Some("100"));
    assert_eq!(query.get("sort").map(String::as_str), Some("added"));
    assert_eq!(query.get("filter").map(String::as_str), Some("all"));
    let delete = reqs.iter().find(|req| req.method == "DELETE").unwrap();
    assert_eq!(delete.route(), "DELETE /api/v1/request/101");
    assert_eq!(delete.header("x-api-key"), Some("k"));
    assert!(delete.body.is_empty());
}

#[tokio::test]
async fn delete_request_allows_own_approved_and_partial_requests() {
    for (status, media_status) in [
        (1, None),
        (1, Some(1)),
        (1, Some(3)),
        (2, Some(2)),
        (2, Some(4)),
    ] {
        let mine = request_row(
            55,
            "tv",
            1399,
            9001,
            status,
            media_status,
            Some(1),
            "tetraslam",
            &[1],
        );
        let seerr = stub(table(vec![
            (
                "GET /api/v1/user".to_string(),
                Reply::ok(users_payload(
                    vec![user_fixture(1, "tetraslam", ACCOUNT)],
                    1,
                    1,
                    1,
                )),
            ),
            (
                "GET /api/v1/request".to_string(),
                Reply::ok(json!({ "results": [mine] })),
            ),
            ("DELETE /api/v1/request/55".to_string(), Reply::empty(204)),
        ]))
        .await;
        let client = mk_client(&seerr.base, "k").await;
        client.delete_request(55).await.unwrap();
        assert_eq!(seerr.count("DELETE /api/v1/request/55"), 1);
    }
}

#[tokio::test]
async fn delete_request_enforces_ownership_and_state_from_fresh_list() {
    let cases: Vec<(&str, Value, SeerrError)> = vec![
        (
            "owned by someone else",
            request_row(101, "movie", 603, 9000, 1, Some(2), Some(2), "bob", &[]),
            SeerrError::Forbidden,
        ),
        (
            "owner absent",
            {
                let mut row = request_row(101, "movie", 603, 9000, 1, Some(2), None, "", &[]);
                row["requestedBy"] = json!({});
                row
            },
            SeerrError::Forbidden,
        ),
        (
            "declined",
            request_row(
                101,
                "movie",
                603,
                9000,
                3,
                Some(1),
                Some(1),
                "tetraslam",
                &[],
            ),
            SeerrError::Conflict,
        ),
        (
            "failed",
            request_row(
                101,
                "movie",
                603,
                9000,
                4,
                Some(1),
                Some(1),
                "tetraslam",
                &[],
            ),
            SeerrError::Conflict,
        ),
        (
            "completed",
            request_row(
                101,
                "movie",
                603,
                9000,
                5,
                Some(5),
                Some(1),
                "tetraslam",
                &[],
            ),
            SeerrError::Conflict,
        ),
        (
            "unknown request status",
            request_row(
                101,
                "movie",
                603,
                9000,
                9,
                Some(2),
                Some(1),
                "tetraslam",
                &[],
            ),
            SeerrError::Conflict,
        ),
        (
            "available media",
            request_row(
                101,
                "movie",
                603,
                9000,
                1,
                Some(5),
                Some(1),
                "tetraslam",
                &[],
            ),
            SeerrError::Conflict,
        ),
        (
            "different request id only",
            request_row(
                999,
                "movie",
                603,
                9000,
                1,
                Some(2),
                Some(1),
                "tetraslam",
                &[],
            ),
            SeerrError::NotFound,
        ),
        (
            "malformed matching row",
            json!({ "id": 101, "status": 1, "requestedBy": { "id": 1 } }),
            SeerrError::InvalidResponse,
        ),
    ];
    for (label, row, expected) in cases {
        let seerr = stub(table(vec![
            (
                "GET /api/v1/user".to_string(),
                Reply::ok(users_payload(
                    vec![user_fixture(1, "tetraslam", ACCOUNT)],
                    1,
                    1,
                    1,
                )),
            ),
            (
                "GET /api/v1/request".to_string(),
                Reply::ok(json!({ "results": [row] })),
            ),
            ("DELETE /api/v1/request/101".to_string(), Reply::empty(204)),
        ]))
        .await;
        let client = mk_client(&seerr.base, "k").await;
        assert_eq!(
            client.delete_request(101).await.unwrap_err(),
            expected,
            "{label}"
        );
        assert_eq!(seerr.count("DELETE /api/v1/request/101"), 0, "{label}");
        assert_eq!(seerr.count_path("/api/v1/request"), 1, "{label}");
    }

    // Unlinked account fails closed before listing.
    let seerr = stub(table(vec![
        (
            "GET /api/v1/user".to_string(),
            Reply::ok(users_payload(
                vec![user_fixture(1, "tetraslam", OTHER)],
                1,
                1,
                1,
            )),
        ),
        (
            "GET /api/v1/request".to_string(),
            Reply::ok(json!({ "results": [] })),
        ),
    ]))
    .await;
    let client = mk_client(&seerr.base, "k").await;
    assert_eq!(
        client.delete_request(101).await.unwrap_err(),
        SeerrError::Unlinked
    );
    assert_eq!(seerr.routes(), vec!["GET /api/v1/user"]);

    // Invalid request ids never hit the network.
    let seerr = stub(table(vec![("GET /never".to_string(), Reply::empty(404))])).await;
    let client = mk_client(&seerr.base, "k").await;
    for bad in [0, -1, i64::MIN] {
        assert_eq!(
            client.delete_request(bad).await.unwrap_err(),
            SeerrError::InvalidInput,
            "{bad}"
        );
    }
    assert!(seerr.requests().is_empty());
}

#[tokio::test]
async fn delete_request_surfaces_delete_races_and_maps_errors() {
    for (reply, expected) in [
        (Reply::empty(404), SeerrError::NotFound),
        (Reply::empty(409), SeerrError::Conflict),
        (Reply::text(403, "no"), SeerrError::Forbidden),
        (Reply::text(401, "no"), SeerrError::Unauthorized),
        (
            Reply::text(500, format!("boom {SENTINEL}")),
            SeerrError::Upstream(500),
        ),
        (Reply::empty(202), SeerrError::InvalidResponse),
    ] {
        let mine = request_row(
            101,
            "movie",
            603,
            9000,
            1,
            Some(2),
            Some(1),
            "tetraslam",
            &[],
        );
        let seerr = stub(table(vec![
            (
                "GET /api/v1/user".to_string(),
                Reply::ok(users_payload(
                    vec![user_fixture(1, "tetraslam", ACCOUNT)],
                    1,
                    1,
                    1,
                )),
            ),
            (
                "GET /api/v1/request".to_string(),
                Reply::ok(json!({ "results": [mine] })),
            ),
            ("DELETE /api/v1/request/101".to_string(), reply),
        ]))
        .await;
        let client = mk_client(&seerr.base, "k").await;
        let err = client.delete_request(101).await.unwrap_err();
        assert_eq!(err, expected);
        assert_eq!(seerr.count("DELETE /api/v1/request/101"), 1);
        assert!(!err.to_string().contains(SENTINEL));
    }
}

// ---- transport, redirect and error mapping -------------------------------

#[tokio::test]
async fn http_failures_map_before_parsing_bodies() {
    for (status, expected) in [
        (400u16, SeerrError::Upstream(400)),
        (401, SeerrError::Unauthorized),
        (403, SeerrError::Forbidden),
        (404, SeerrError::NotFound),
        (409, SeerrError::Conflict),
        (418, SeerrError::Upstream(418)),
        (500, SeerrError::Upstream(500)),
        (502, SeerrError::Upstream(502)),
        (503, SeerrError::Upstream(503)),
    ] {
        for body in [
            json!({ "results": [] }).to_string(),
            format!("not json {SENTINEL}"),
        ] {
            let seerr = stub(table(vec![(
                "GET /api/v1/search".to_string(),
                Reply::text(status, body.clone()),
            )]))
            .await;
            let client = mk_client(&seerr.base, "k").await;
            let err = client.search("matrix", 1).await.unwrap_err();
            assert_eq!(err, expected, "status {status}");
            assert!(!format!("{err} {err:?}").contains(SENTINEL));
            assert_eq!(seerr.count("GET /api/v1/search"), 1);
        }
    }

    // 200 shapes that are not valid JSON or not the expected schema.
    for body in [
        Reply::text(200, ""),
        Reply::text(200, "<html>login</html>"),
        Reply::text(200, SENTINEL),
        Reply::ok(json!({})),
        Reply::ok(json!([])),
    ] {
        let seerr = stub(table(vec![("GET /api/v1/search".to_string(), body)])).await;
        let client = mk_client(&seerr.base, "k").await;
        assert_eq!(
            client.search("matrix", 1).await.unwrap_err(),
            SeerrError::InvalidResponse
        );
    }
}

#[tokio::test]
async fn oversized_response_body_is_rejected() {
    let body = "x".repeat(8 * 1024 * 1024 + 64);
    let seerr = stub(table(vec![(
        "GET /api/v1/search".to_string(),
        Reply::text(200, body),
    )]))
    .await;
    let client = mk_client(&seerr.base, "k").await;
    assert_eq!(
        client.search("matrix", 1).await.unwrap_err(),
        SeerrError::InvalidResponse
    );
}

#[tokio::test]
async fn seerr_client_rejects_redirects_without_contacting_second_listener() {
    let second = stub(table(vec![
        ("GET /api/v1/status".to_string(), status_reply("3.4.1")),
        (
            "GET /api/v1/user".to_string(),
            Reply::ok(users_payload(vec![user_fixture(1, "u", ACCOUNT)], 1, 1, 1)),
        ),
        (
            "GET /api/v1/search".to_string(),
            Reply::ok(json!({ "results": [] })),
        ),
    ]))
    .await;
    let target = format!("{}/api/v1/status", second.base);
    let first = stub(move |_req: Recorded| -> ReplyFuture {
        let target = target.clone();
        Box::pin(async move { Reply::redirect(target) })
    })
    .await;
    let client = mk_client(&first.base, SENTINEL).await;

    let status = client.status().await;
    assert!(!status.active);
    assert_eq!(status.error.as_deref(), Some("Seerr returned HTTP 302"));
    assert_eq!(first.requests().len(), 2);
    assert!(
        second.requests().is_empty(),
        "redirect target must not be contacted"
    );

    let err = client.search("matrix", 1).await.unwrap_err();
    assert_eq!(err, SeerrError::Upstream(302));
    assert_eq!(first.requests().len(), 3);
    assert!(
        second.requests().is_empty(),
        "redirect target must not be contacted"
    );
    for req in first.requests() {
        assert_eq!(req.header("x-api-key"), Some(SENTINEL));
    }
}

#[tokio::test]
async fn transport_errors_omit_url_and_credentials() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let client = mk_client(&format!("http://127.0.0.1:{port}"), SENTINEL).await;
    let err = client.search("matrix", 1).await.unwrap_err();
    assert_eq!(err, SeerrError::Transport);
    let rendered = format!("{err} {err:?}");
    assert!(!rendered.contains(SENTINEL), "{rendered}");
    assert!(!rendered.contains(&port.to_string()), "{rendered}");
    assert!(!rendered.contains("127.0.0.1"), "{rendered}");
}

#[tokio::test]
async fn sentinel_key_never_appears_in_outward_errors_or_dto_json() {
    let seerr = stub(table(vec![
        (
            "GET /api/v1/status".to_string(),
            Reply::text(
                500,
                format!("saw {SENTINEL} at http://127.0.0.1/?api_key={SENTINEL}"),
            ),
        ),
        (
            "GET /api/v1/user".to_string(),
            Reply::text(500, format!("body {SENTINEL}")),
        ),
    ]))
    .await;
    let client = mk_client(&seerr.base, SENTINEL).await;
    let status = client.status().await;
    let rendered = format!(
        "{status:?} {} {:?}",
        serde_json::to_string(&status).unwrap(),
        status.error
    );
    assert!(!rendered.contains(SENTINEL), "{rendered}");
    assert_eq!(status.error.as_deref(), Some("Seerr returned HTTP 500"));
    assert!(!status.configured || !status.active);
    for error in [
        SeerrError::NotConfigured,
        SeerrError::InvalidInput,
        SeerrError::Unauthorized,
        SeerrError::Forbidden,
        SeerrError::Unlinked,
        SeerrError::NotFound,
        SeerrError::Conflict,
        SeerrError::Timeout,
        SeerrError::Transport,
        SeerrError::InvalidResponse,
        SeerrError::Upstream(500),
    ] {
        assert!(!format!("{error} {error:?}").contains(SENTINEL));
    }
}
