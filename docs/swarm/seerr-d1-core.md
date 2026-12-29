# SD1 · Seerr 3.4.1 core contract

Stage 1 design only. The parent verified the endpoint inventory in `seerr:live_contract`. Field fallbacks, pagination, failure behavior and writes below are implementation targets to prove with fixtures, not claims about production.

## Boundary and lifecycle

`runefin-core/src/lib.rs` adds `pub mod seerr;`. Keep the existing `pub use models::*`. `runefind` owns one in-memory client per trusted config generation and selected Jellyfin account. Coalesce concurrent resolution, cache failures briefly, expire successful resolutions (e.g. 5 minutes), evict on auth rejection or settings/account change. Never hold a state/DB lock over I/O. Discard stale results. A mutation is one request for one `(account, media_type, tmdb_id)` or deletion of one request ID. Serialize conflicting writes in the daemon, never retry a write on ambiguous failure, and refresh before offering another attempt.

### `models.rs` · public fields and wire types

Notation: all fields below are `pub`; `S = String`, `O<T> = Option<T>`, `V<T> = Vec<T>`. Derive Clone, Debug, Serialize, Deserialize. Read structs also derive Default with container `#[serde(default)]`. Use snake_case field and enum names. Create requires both identity fields; reject unknown fields (especially `user_id`), missing options mean `None`.

```rust
enum SeerrAuthSource { Config, Env, Opa, JellyfinEnhanced }
struct SeerrStatus {
    configured: bool, active: bool, version: O<S>, source: O<SeerrAuthSource>,
    seerr_user_id: O<i64>, error: O<S>,
}
struct SeerrSearchResult {
    id: i64, media_type: S, title: S, year: O<S>, overview: O<S>, poster_path: O<S>, status: O<S>,
    backdrop_path: O<S>, vote_average: O<f64>, jellyfin_media_id: O<S>,
    media_status_code: O<i32>, request_status_code: O<i32>, is_in_library: bool,
}
struct SeerrDiscoverPayload {
    status: SeerrStatus, trending: V<SeerrSearchResult>, movies: V<SeerrSearchResult>,
    tv: V<SeerrSearchResult>, upcoming_movies: V<SeerrSearchResult>, upcoming_tv: V<SeerrSearchResult>,
}
struct SeerrDetail {
    id: i64, media_type: S, title: S, tagline: O<S>, year: O<S>, overview: O<S>,
    runtime_mins: O<i32>, vote_average: O<f64>, status_text: O<S>, media_status: O<i32>,
    jellyfin_media_id: O<S>, poster_path: O<S>, backdrop_path: O<S>,
    genres: V<S>, cast: V<S>, directors: V<S>, seasons: V<SeerrSeason>,
    requests: V<SeerrRequestSummary>, similar: V<SeerrSearchResult>, download_progress: O<f64>,
}
struct SeerrSeason {
    season_number: i32, name: S, episode_count: i32, air_date: O<S>, media_status: O<i32>,
}
struct SeerrRequestSummary {
    id: i64, request_status: i32, requested_by: O<S>, created_at: O<S>, seasons: V<i32>, can_remove: bool,
}
struct SeerrRequestItem {
    id: i64, media_type: S, tmdb_id: i64, title: S, year: O<S>, poster_path: O<S>,
    request_status: i32, media_status: O<i32>, requested_by: O<S>, requested_by_id: O<i64>,
    created_at: O<S>, seasons: V<i32>, jellyfin_media_id: O<S>, download_progress: O<f64>, can_remove: bool,
}
struct SeerrProfileOption {
    server_id: i32, profile_id: i32, name: S, root_folder: O<S>, is_default: bool, is_4k: bool,
}
struct SeerrCreateRequest {
    media_type: S, tmdb_id: i64, seasons: O<V<i32>>, server_id: O<i32>, profile_id: O<i32>, root_folder: O<S>,
}
```

### `seerr.rs` · signatures

```rust
type R<T> = Result<T, SeerrError>;
pub(crate) struct SeerrResolvedAuth { base_url: String, api_key: String, source: SeerrAuthSource }
pub enum SeerrError {
    NotConfigured, InvalidInput, Unauthorized, Forbidden, Unlinked, NotFound,
    Conflict, Timeout, Transport, InvalidResponse, Upstream(u16),
}
impl SeerrStatus { pub fn unavailable(error: &SeerrError) -> Self; }
impl SeerrClient {
    pub async fn resolve(cfg: &Config, jf: &JellyfinClient, jellyfin_user_id: &str) -> R<Self>;
    pub async fn status(&self) -> SeerrStatus;
    pub async fn resolve_user_id_by_jellyfin_id(&self, jellyfin_id: &str) -> R<Option<i64>>;
    pub async fn search(&self, query: &str, page: u32) -> R<Vec<SeerrSearchResult>>;
    pub async fn discover_home(&self) -> R<SeerrDiscoverPayload>;
    pub async fn detail(&self, media_type: &str, tmdb_id: i64) -> R<SeerrDetail>;
    pub async fn list_requests(&self, filter: &str, take: u32) -> R<Vec<SeerrRequestItem>>;
    pub async fn list_profiles(&self, media_type: &str) -> R<Vec<SeerrProfileOption>>;
    pub async fn create_request(&self, req: &SeerrCreateRequest, seerr_user_id: i64) -> R<SeerrRequestSummary>;
    pub async fn delete_request(&self, request_id: i64) -> R<()>;
}
```

## Resolution and credentials

1. Select the first nonblank nonmasked key: `cfg.ecosystem.seerr_api_key`, `SEERR_API_KEY`, then bounded off-runtime `opa read op://Agents/SEERR_API_KEY/credential` (see `ecosystem.rs:283,629`, `config.rs:331`). Use only `cfg.ecosystem.seerr_url` with these keys. No plugin lookup or fallback on rejected credentials. Suppress process output, bound its lifetime, and reap it on timeout.
2. Otherwise use `JellyfinClient::admin_list_plugins` (`jellyfin.rs:879`, `GET /Plugins`). Match the enabled `Jellyfin Enhanced` by name, not a deployment-specific ID. Validate the returned UUID before interpolating it. New crate-private helper reads `GET /Plugins/{id}/Configuration` using Jellyfin's no-redirect authenticated transport. Extract only `JellyseerrEnabled == true`, nonblank `JellyseerrApiKey` and `JellyseerrUrlMappings`; never expose raw config.
3. Split mapping lines as `jellyfin|seerr`. Compare normalized scheme, host, effective port and case-sensitive base path (trim terminal slashes) to `cfg.jellyfin_url`. Reject ambiguous matches or unsafe destinations. No match: use the trusted configured fallback. Accept absolute HTTPS bases, HTTP only for trusted loopback tests/local service; reject userinfo, query, fragment and missing host. Preserve base paths. Never forward Jellyfin headers to Seerr or vice versa. Preserve `runefind/api.rs:334` origin-change guard.
4. Neither client nor auth derives Debug/Serialize. Never insert resolved credentials into `Config`, `Config::save` (`config.rs:223`), SQLite, events, logs, errors or CLI. Keep `/config` masking and round-trip behavior. For zero plaintext writes, read legacy explicit keys without copying them to new saves; migrate to external secret storage before removing an existing value, otherwise block a save that would silently lose it. Test `sanitize_url_secrets` with `JellyseerrApiKey` and `X-Api-Key`; redaction is defense in depth. Do not pass through raw service/user objects, even on success.

## HTTP and mapping rules

One reusable no-redirect client, sensitive `X-Api-Key`, 3 s connect / 10 s total per call, bounded bodies and aggregate deadline. Paths below follow `/api/v1`. Validate inputs before building URLs. Private wire parsers require essential fields; public DTO defaults must not turn malformed upstream JSON into success. Map 401/403/404/409 before parsing, other HTTP failures to `Upstream(code)`, timeout/transport/schema separately. `Display` uses fixed text only, no raw causes, URLs, headers or response bodies. Reject redirects. Never blindly replay.

| Operation | Binding and failure behavior |
|---|---|
| Resolve / status | Bind the trusted Jellyfin user, never an ID from POST. `GET /status` yields version; verify authenticated access separately (`GET /user?take=50&skip=…`). Compare parsed UUIDs, including compact/hyphenated forms, across pages; stop at end, fail closed on repeated/incomplete pages or ambiguity. Never match by name or default to owner. Cache the lookup result with the client. No auth: `unavailable` gives false/false, no source/ID, safe reason. Auth resolved: configured true, retain source even if inactive. A public status 200 alone cannot prove active. Verified but unlinked: active true, ID absent, safe explanation, browsing only. |
| Search / discover | Encode trimmed `query`, positive `page` for `/search`; blank returns empty. Concurrent page 1 `/discover/{trending,movies,tv,movies/upcoming,tv/upcoming}`. Parse `results`, preserve order, dedupe per shelf by `(media_type,id)`. Skip people; allow known shelf type fallback if omitted. Partial failure: empty affected shelf plus safe `status.error`; all failed: return error. Auth failures invalidate the client. |
| Detail | Positive ID, `movie` or `tv` only. `GET /{type}/{id}` and `/{type}/{id}/similar?page=1` concurrently. Similar failure alone leaves `similar=[]`. Read title/name, releaseDate/firstAirDate, runtime/episodeRunTime, production `status` separately from `mediaInfo.status`, genre names, credits.cast names and crew directors. Join season metadata to `mediaInfo.seasons` by season number, not position. Parse `mediaInfo.requests` separately. Progress is finite percent 0–100 from verified download data, else absent. |
| Requests | `/request?take=…&sort=added&filter=…`, validate allowlisted upstream filter and `1..=100`. Map `results[].id` as request ID, `media.tmdbId` as TMDB ID, status and `media.status` separately, `requestedBy.id` and display name only, `createdAt`, `seasons[].seasonNumber`. Never use internal `media.id` as TMDB ID. Missing metadata: dedupe lookups by typed ID, bounded concurrency (4), no recursive similar fetch, retain rows on failure with e.g. `Movie #42`. Counts refer to loaded rows only. |
| Profiles | Movie → `/service/radarr`, TV → `/service/sonarr`, then `/{id}` per server. Project only server/profile IDs, profile name, root folder, default server + active profile match and 4K flag. Never expose service keys. Resolve submitted selections against current options; derive root from the server, reject mismatches. Don't silently route a standard request to a 4K server. Absent overrides use server defaults. |
| Create | Require linked ID equal to bound account. Fresh detail preflight. POST `/request` with `mediaType`, `mediaId`, `userId`, optional validated `serverId`, `profileId`, `rootFolder`, TV `seasons` only. Parse successful request object as summary. A no-op response without a created request is not success; map verified duplicate/no-eligible-season response and 409 to Conflict, refresh detail and requests. Malformed success means outcome unknown, reconcile before retry. |
| Delete | `can_remove` only when a known linked user owns a pending request. Re-read `/request/{id}` (verify fixture or use fresh list and fail closed if absent) to enforce ownership and state immediately before `DELETE /request/{id}`. Accept empty 204. The upstream check and delete are not atomic; surface races, refresh on conflict/not found. |

**Cards and actions.** Preserve legacy `status` strings (`None` if absent; 1 Unknown, 2 Pending, 3 Processing, 4 Partially Available, 5 Available). Keep raw codes. Request status 1 Pending Approval, 2 Approved, 3 Declined, 4 Failed, 5 Completed. Prefer active requests over historical ones, newest within each group. Unknown future codes cannot authorize a write. `jellyfin_media_id` is a candidate only; daemon verifies against the local catalog or fills by unique typed TMDB match before setting library/play affordances. No title matching. Preserve absolute TMDB w342 `poster_path`; use w1280 `backdrop_path`. Accept only a single safe image filename from upstream, construct fixed-origin URLs, and proxy by validated basename only.

**TV.** Exclude season 0 by default. Omitted seasons means all eligible regular seasons, never literal `"all"`. Build a sorted unique positive list from fresh detail. Exclude available, pending, processing, or covered by active requests. Partial series can request uncovered seasons; never infer that all seasons are available from one local episode. Reject empty explicit lists, nonexistent seasons, movie season fields and unknown coverage. Stale choices conflict rather than silently shrinking a selection. If no eligible season remains, don't POST.

## Integration and acceptance

- SD2 appends `profiles` to flat detail at the daemon boundary, strips `root_folder` from public profile options, and rejects caller-supplied roots. Filter values: `all|pending|approved|processing|available`. Mine compares `requested_by_id` with a known linked ID, never two nulls. Verify `/user` pagination, service profile field names, request `type` vs `mediaType`, and POST object vs singleton array before freezing wire fixtures. Treat a verified 202 no-op as Conflict.
- Move `ecosystem.rs:102–211` to the client. Migrate **all three** callers (`runefind/src/api.rs:486,1539,1556`) together. Keep old free-function signatures as deprecated explicit-key adapters if needed; the old request signature lacks identity and must fail closed with `Unlinked`, never issue an owner request. Keep `/search?seerr=true` local hits independent, `/seerr/search` a vector, and `/seerr/request` accepting `{media_type,tmdb_id}`. Do not regress `runefin-cli/src/main.rs:692,1116`.
- Serde defaults preserve old JSON, not Rust struct literals. Update `runefin-app/src/main.rs:2337` and the core constructor with `..Default::default()`. Preserve `client.rs:609` local-first ordering and `state.rs:1780` stale-result checks. Replace `commands.rs:339` substring gating with code-aware sheet entry, not a blind POST. Preserve the existing palette test for pending/partial rows.
- Stage 2 loopback fixtures: key precedence and zero plugin hits on explicit auth; disabled plugin, path mismatch, unsafe mapping, 302 to a second listener (zero requests), sentinel missing from every outward channel and saved config; paged, unlinked and switched identities; old card JSON and legacy POST; mixed shelves and malformed similar; sparse request metadata and profile defaults; specials/partial/overlapping seasons; duplicate, timeout after commit, unauthorized removal and empty 204. Assert exact method/path/header/body and write counts. No live mutations.
