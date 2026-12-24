# Division 9: native Jellyfin Admin

Stage 1 blueprint, 2026-12-24. Target: tetrapod, Jellyfin 12.0.0. Keep the two levels in `BRIEF.md`: Daily Ops opens on live streams, health, scan and recent errors; Full Dashboard has searchable sections for users, keys, libraries, tasks, plugins and logs. Keep Identify and Edit Metadata on the item detail page, reachable from Daily Ops through item search. Search dashboard section titles and action names locally, never secrets or log bodies.

## Evidence and limits

The five audits covered API parity, keyboard handling, live telemetry, keys/policy and logs/tasks. The API audit compared the [12.0.0 contract](https://api.jellyfin.org/openapi/jellyfin-openapi-stable.json) with [v12.0 server source](https://github.com/jellyfin/jellyfin/tree/v12.0/Jellyfin.Api/Controllers) (the stable spec URL rolls forward; pin the server version in fixtures). Loopback GETs returned **normalized daemon JSON**, not upstream payloads. Counts: 6 sessions, 3 libraries, 27 tasks, 8 users, 3 keys, 8 plugins, 46 logs. Trimmed examples, identifiers omitted:

```json
{
  "server": {"server_name":"tetrapod","version":"12.0.0","operating_system":"","has_pending_restart":false,"can_self_restart":true},
  "session": {"client":"Jellyfin Web","device_name":"Safari iPhone","now_playing_id":null,"play_method":"","is_transcoding":false,"supports_remote_control":false},
  "library": {"name":"Shows","collection_type":"tvshows","locations":["/media/shows"]},
  "task": {"name":"Audio Normalization","category":"Library","state":"Idle","current_progress_percentage":null,"last_execution_status":"Completed"},
  "user": {"is_admin":false,"is_disabled":false,"is_hidden":true,"enable_video_transcoding":true,"enable_remote_access":true},
  "api_key": {"app_name":"Seerr","access_token":"<redacted>","is_active":false},
  "plugin": {"name":"AudioDB","version":"12.0.0.0","status":"Active"},
  "log": {"name":"log_20261224.log","date_modified":"2026-12-24T15:22:00Z","size":573883}
}
```

No sessions were playing or controllable. All tasks were idle. Live write behavior, active telemetry, remote command delivery and running bars are **unproven**. No live mutations. A scratch headless probe exercised the real app view and key handler for the three existing forms. Other UI findings are source-based.

## 1. Establish the boundary before adding controls

One operation targets one server and one stable resource ID, never a row index. Jellyfin owns persisted state. `runefin-core/src/{jellyfin,models}.rs` owns upstream DTOs and normalization; `runefind/src/api.rs` owns authorization, validation and writes. `runefin-app/src/client.rs` owns transport; `state.rs::App::poll` owns freshness, drafts and feedback. `runefin-cli/src/main.rs::AdminCmd` consumes the same daemon routes. All paths below start in `crates/`, or in `runefin-app/src/` for UI files.

* **Access gate:** `runefind/src/main.rs` serves one router over TCP and the Unix socket. `api.rs:122` allows permissive CORS, and `/admin/overview` and `/admin/api-keys` expose full tokens. CORS alone cannot authorize writes. Before adding privileged actions, split protected routes from public media transport. Use the existing owner-only runtime socket for native admin and CLI calls (verify runtime directory ownership and socket mode 0600); deny untrusted TCP access to admin and equivalent cast writes, including simple cross-origin POSTs. Coordinate app/CLI migration, including the daemon URL override, in one release; fail closed on missing socket, never silently downgrade. Preserve stream proxy behavior. Test both listeners. Socket client compatibility and deployment are gates, not assumed.
* **Secrets:** replace raw keys on list/overview with `{handle,app_name,date_created,masked,is_current}`. Map a daemon-issued opaque handle to exactly one token for the current server, stable across refreshes; invalidate on removal, reconnect or daemon restart. Reject unknown handles, never match by name. The three live `is_active:false` values do not indicate actual usage. Remove that indicator. Migrate CLI revoke and UI together. Resolve tokens only inside protected copy/revoke handlers. Never log request bodies, secret-bearing debug values, upstream token URLs or raw exception text.
* **Status and freshness:** replace eight `unwrap_or_default()` fallbacks in `get_admin_overview` with per-section outcomes (`errors` map, default empty for older JSON). Merge only successful sections; distinguish unknown, empty and stale. Preserve upstream 400/403/404/409 with safe `{error}`; transport failures become 502/504. Add `client.rs::admin_mutation` checking status before decoding, including empty 204s. Always send a terminal result, including on timeout or decode failure. Handle overview failure with Retry instead of infinite loading. Honor `is_error` in `state.rs` with danger toasts.
* **Write contract:** `AdminMutationDone { request_id, target, result }` routes errors inline for an open form, otherwise to a toast. Disable repeat submissions for the same operation while pending. On success invalidate and refetch the affected sections below, even if the dialog closed. If off-route, mark dirty for next entry. A refresh failure is not a failed write. On ambiguous timeout reconcile via read, never auto-retry a write. Today task run/stop, user delete/policy, revoke and item refresh can announce success on failure.
* **Large writes:** policies, metadata, library options, task triggers and repository lists are replacements. Read the complete raw object/list, keep a baseline, serialize daemon writes per target, re-read before save, reject conflicting edits with 409 and offer reload. Merge only allowlisted edits, preserving unknown fields. A daemon lock cannot exclude outside writers; absent an upstream conditional write, the final read/write race remains unproven.

## 2. One poll clock, independent data

Pass `now` from `main.rs::poll` to `App::poll(now,tx)`. Drain navigation/playback responses, reconcile the actual route, then apply tagged admin replies and schedule work. `setup`, `ReadyToPlay` and `stop_playback` can bypass `navigate`. Use a shared route-transition hook for immediate invalidation, with poll-time reconciliation as a backstop.

| Scope | Read | Schedule |
|---|---|---|
| Admin entry, manual refresh, successful structural write | `GET /admin/overview` | Once, coalesce concurrent requests. Retry failed initial load with backoff or Retry. Do not re-fetch eight sections every tick. |
| Any `Route::Admin(_)` | `GET /sessions` | First due 5 s after entry, then every 5 s. Tab switches preserve cadence. |
| Tasks tab | `GET /admin/tasks` | On entry if stale, every 5 s while visible. Run/Stop or scan success forces immediate tasks refresh, then normal cadence. |
| Logs tab | `GET /admin/logs` then `/admin/logs/{name}?tail=1000` | Fresh index once per entry, explicit file selection or Refresh for content. Search is local. |
| Successful Identify, edit or item refresh | `FetchDetail(item_id)` | Refresh the affected detail/cache, not the unrelated overview. |

Implement `AdminPoll { generation, active, sessions, tasks, overview }` with per-lane `{due, in_flight: Option<request_id>, last_success, error}`. Tag each read with server, generation and increasing request ID. Use a per-section high-water mark so an old overview cannot overwrite a newer sessions/tasks read. On invalidation during a read queue one trailing refresh. `tx.wake_at(earliest_due)` drives idle frames. Advance deadlines from dispatch, skip missed slots, never overlap a lane. Bound lightweight reads to 10 s and release on every terminal path. Leaving Admin increments generation, clears deadlines, cancels queued work and ignores in-flight replies; a previously scheduled wake sends nothing. Invalidate tab-local work on tab exit. Never let an old reply clear a newer pending flag. Keep last good data and show one stale warning with age, not repeated toasts.

Also tick `toasts.tick(now,tx)`, all `ConfirmState::tick(now)` maps and copy feedback on every poll, including outside Admin. Combine repaint flags without short-circuiting timers. Schedule expiration wakes when arming. Prune removed IDs on fresh snapshots, disarm on exit. Missing ticks currently leave confirmations visibly armed past 4 s (a late press re-arms rather than executing).

## 3. Daily Ops

In `models.rs::RemoteSession` add defaulted `transcode_kind`, `source_video_codec`, `source_fps`, `hw_accel`, `supported_commands`, device ID, bitrate and dimensions. In `jellyfin.rs::parse_session` ignore null `TranscodingInfo`. Use `NowPlayingItem.MediaStreams` video codec and valid positive `AverageFrameRate` below 1000, else valid `RealFrameRate`. Preserve existing output codec, `Framerate` and reasons.

| Evidence | Classification |
|---|---|
| Video present, `IsVideoDirect=false` | Video encode |
| Video direct or audio-only, `IsAudioDirect=false` | Audio encode |
| Both direct in an active conversion job | Remux |
| Incomplete job flags or `PlayMethod=Transcode` awaiting details | Unknown / starting |
| No job or transcode method | Direct or idle |

Derive legacy `is_transcoding` and `transcoding_count` consistently for audio, video and unknown, excluding remux. Count confirmed video separately. In `views/admin.rs::daily_ops` extract `session_card`, order playing first then user and ID. Keep the existing played/runtime meter, clamp to [0,1] and omit for missing/zero runtime. Render `HEVC → H264 · encoding at 18 fps · source 24 fps`, flag below-source throughput, humanize reasons. Omit unknown values. Use a crimson Graviton CPU alert for confirmed software video encoding; missing acceleration is **unverified**, label “video transcode · acceleration unknown” rather than claiming CPU. Never flag remux, audio or confirmed hardware as CPU. Clear on a successful clean snapshot only.

* Message opens `Dialog::SessionMessage {session_id,label}`. Require remote control and `DisplayMessage`; validate nonblank in UI and `post_cast_message`. POST `/cast/{id}/message` with `{"header":"Message from the server admin","text":"…"}`.
* Stop Stream uses `/cast/{id}/playstate` with `{"command":"Stop"}`. Require playing and remote support. Arm by `(session_id,item_id)`, disarm on title change, recheck target before sending. Explain disabled controls. Say “stop sent” and refresh sessions after 1 s: upstream 204 does not prove delivery. Device logout is a separate destructive action, never a fallback.

## 4. Dialogs, users and keys

`overlays.rs::{mount,close_dialog,create_user_panel}`: add username `.on_submit` calling the same `submit_user` as password and Create. Preserve observed Tab order name → password → Cancel → Create → wrap. Key creation and both Identify fields already submit. Make `theme.rs::{primary_cta,glass_cta,ghost_action}` focusable labeled buttons where used as triggers. Share `focus_return_key(&Dialog,&Route) -> String` between mount and close; `.on_close_tx(close_dialog)` and `tx.return_focus(key,tx.by_keys())` cover mouse and keyboard. Use this path for success, Escape and Cancel. Fall back to section heading if the row vanished. Focused controls take precedence over Detail play shortcuts. Handle Escape on an armed button before dismissing the sheet.

`state.rs::AdminForms`: store a monotonically unique pending ID, per-form error, and drafts. Validate before sending, reject blank names while preserving internal spaces. Keep text, including secure fields, until confirmed success or explicit dismissal. Clear secrets and detach the pending ID on close. Escape does not cancel a dispatched server mutation. Late replies may invalidate data but cannot modify a different dialog. Guard Enter/Space on focused buttons against duplicate activation.

* **Users:** `views/admin.rs` rows show Manage and Delete. Hide self-delete. `Dialog::ManageUser {user_id}` reads current state, with video transcoding, remote access and account enabled (`!is_disabled`) switches. Forward `enable_remote_access: Option<bool>` through `DaemonReq::AdminUserPolicy`. Prevent self-disable/demotion, disabling admins and demoting the last admin in the daemon as well as UI. Confirm role changes. Preserve both provider IDs and all unrelated policy fields. Show pending state until refreshed.
* **Password:** `Dialog::ResetPassword {user_id,name}` with masked password and confirmation, explicit sign-out warning. Reject blank or unequal values, never trim actual password. `AdminUserPassword` → `POST /admin/users/{id}/password {"password":"…"}` → `admin_set_user_password` → `POST /Users/Password?userId=… {"NewPw":"…"}`. Never send `ResetPassword:true` (blanks password). CLI `user-password` reads stdin, not argv. Refresh users after success.
* **Keys:** `keys_plugins_tab` uses stable handle keys. Copy click → protected `POST /admin/api-keys/{handle}/copy` → transient secret response (`no-store`) → `tx.copy(token)` once on the UI thread if the originating view is still valid. Drop the payload immediately, show short copied feedback without echoing it. Clipboard history may retain it. No full token in row state, element IDs, overview or CLI list. Key creation returns no token; refresh and copy from the chosen row. `delete_admin_api_key` refuses the daemon's own key before upstream I/O.
* **Confirmations:** first press arms Delete User or Revoke Key, second within four seconds sends once. Escape, blur, expiration, target removal and route exit disarm. Late press only re-arms. Freeze while pending.
* **Identify:** `views/detail.rs` initializes query and year from this item, clearing absent year. `overlays.rs` distinguishes invalid optional year, searching, zero matches and server errors. Tag searches by dialog, item and sequence, discard stale replies. Keep Apply open on error. Allow a longer timeout than the current 45 s for full refresh; reconcile ambiguous results before retry. Refresh detail on success.

## 5. Logs and scheduled tasks

Add `runefin-app/src/logs.rs` with `newest`, `parse` and `matches`. In `AdminForms` keep separate `log_search`, `log_level`, `log_entries`, `selected_log`, loading/error and one-shot autoload state. Prefer newest `log_*` by parsed RFC3339 `date_modified`, otherwise newest available. A newer FFmpeg/plugin file must not displace the main log. Manual selection cancels autoload. Guard reads by tab generation, name and request ID, including same-file reloads. `client.rs::AdminLogRead` must check status; 502 is not an empty file.

* Parse once on receipt. A `[timestamp] [LEVEL]` header starts an entry. Attach continuation frames to that entry; keep orphan prefix unclassified. Headerless files get one entry per line. Recognize ERR/ERROR/FTL/FATAL, WRN/WARN/WARNING, INF/INFO and DBG/DEBUG/VRB. Ignore tags inside messages. Live 180-line tail held 17 entries, including 147 stack frames. The daemon currently downloads the entire file; bound retained bytes and lines, flag truncation and measure rendering at 1000 lines.
* `logs_tab`: separate SearchBar plus All/ERR/WRN/INF and matched/total count. Match case-insensitive substring across the entire entry AND severity. Highlight only the tag and matching substrings using original byte boundaries. Preserve readable body text and scroll position while filtering, open latest at bottom. Distinguish loading, failed, empty and no matches. `main.rs::on_key`: `/` focuses `log-filter-input` before palette; Escape clears filter before navigation; suppress shortcuts only while focused. Add `footer_hints` and `RUNEFIN_SCENE=admin-logs|admin-tasks` through normal entry hooks.
* `tasks_tab` already draws `meter`. Running with finite percent: clamp 0–100 and divide by 100 once. Unknown progress: indeterminate track and “starting”, never fake 0%. Cancelling: “stopping”, disable Stop. Idle: last result, duration and error if available. Key by task ID. Reconcile Run/Stop via the shared tasks lane, no second timer.

## 6. Remaining dashboard coverage and routes

Existing daemon routes are in `runefind/src/api.rs:85–122`. Keep their clients working except the coordinated sensitive-route migration above. The following additions are proposed, not deployed. For each add a core method, daemon handler, app request/result and `AdminCmd` equivalent with `--json` tests. Encode path segments/query values, validate server capabilities and confirm destructive scope.

| Area / existing behavior | Proposed daemon → Jellyfin 12 |
|---|---|
| Server flags only | Extend `server_info` from `GET /System/Info` with update/shutdown/product fields, optional storage via `/System/Info/Storage`. `POST /admin/server/restart` → `POST /System/Restart` only if `can_self_restart`; show reconnect state and verify server ID after return. Shutdown separate, opt-in. |
| Session list, message and Stop | For explicit “sign out device”, `DELETE /admin/devices?id=…` → `DELETE /Devices?id=…`. Warn that every login on this device is revoked; disallow missing ID. |
| `/admin/scan` and virtual folder list | Surface `RefreshProgress/RefreshStatus`. `POST/DELETE /admin/libraries` → `/Library/VirtualFolders?name=…&refreshLibrary=…` (create adds `collectionType`, `paths` and `{"LibraryOptions":{…}}`). `POST /admin/libraries/rename` → `/Library/VirtualFolders/Name?name=…&newName=…&refreshLibrary=…`. |
| Library paths and options missing | `POST/DELETE /admin/libraries/paths` → `/Library/VirtualFolders/Paths?refreshLibrary=…` with add body `{"Name":"Shows","PathInfo":{"Path":"/media/shows2"}}` or delete query `name,path`. `POST /admin/libraries/options` → `/Library/VirtualFolders/LibraryOptions` with `Id` and full `LibraryOptions`. |
| Tasks list/run/stop | Add key, hidden, start, error and trigger fields. `POST /admin/tasks/{id}/triggers` → `/ScheduledTasks/{id}/Triggers`, complete array e.g. `[{"Type":"DailyTrigger","TimeOfDayTicks":144000000000}]`; support weekly, interval and startup too. |
| Users create/delete/list and four policy flags | `POST /admin/users/{id}/rename` → `POST /Users?userId=…` with full UserDto. Add password presence and last login. Extend `/admin/users/{id}/policy` → `/Users/{id}/Policy` for hidden, audio/remux, downloads, deletion, libraries, session/bitrate limits, lockout, parental and SyncPlay controls. |
| Plugins list only | Expose `CanUninstall`, `HasImage`. `POST /admin/plugins/{id}/{version}/{enable,disable}` → `/Plugins/{id}/{version}/{Enable,Disable}`; DELETE version for uninstall. Map configuration GET/POST to `/Plugins/{id}/Configuration`, catalogue GET `/Packages`, install POST `/Packages/Installed/{name}?assemblyGuid=…&version=…&repositoryUrl=…`, repository list GET/POST `/Repositories`. Confirm source and show restart requirement. |
| Log files only | `GET /admin/activity?startIndex=…&limit=…` → `/System/ActivityLog/Entries` with bounded pagination. |
| Movie/Series search and apply, CLI search only | Extend `/admin/identify/search` → `POST /Items/RemoteSearch/{Type}` with `{"ItemId":"…","SearchInfo":{"Name":"…","Year":2024,"ProviderIds":{"Tmdb":"123"}},"IncludeDisabledProviders":false}`. Allowlist supported types. Add CLI apply via `/admin/identify/apply/{id}`. Expose refresh modes instead of always replacing metadata and images. |
| No metadata editor | `GET /admin/items/{id}/metadata` reads `/Items/{id}/MetadataEditor` choices plus raw `/Items/{id}?userId=…`. POST edits to daemon, merge into raw DTO, POST `/Items/{id}`. Never serialize from `MediaItem`: omitted overview, ratings, year and `LockData` can be cleared. Warn about series/season tag and rating cascades. |

## 7. Delivery and acceptance

1. **Boundary and results first.** In `runefind/tests/api_tests.rs` use a loopback Jellyfin stub with configured client and user. Prove unauthorized TCP denied, authorized local client works, no token on overview/list, self-key revoke blocked, stale handle rejected. Cover 204, 403, malformed JSON, timeout, partial overview and failed refresh after successful write. Verify exact upstream method/query/body and preservation of unrelated fields.
2. **Lifecycle and dialogs.** Reuse `overlays.rs` bridge fixture with response sender and a fake clock. Test 0/4.99/5 s, idle wake, slow reply, navigation through playback, exit/re-entry, stale overview after a newer poll and stale-data recovery. Headless real `poll`/`on_key`: Tab wrap, both Enter fields, Escape and focus return after mouse/keyboard open, no accidental Detail play, double-submit, failed submit retaining fields, secret cleanup, stale Identify and late success after reopening. Update tests expecting immediate close.
3. **Operational views.** Fixture video/audio/remux/null/unknown/hardware and old daemon JSON; ensure CPU warnings survive failed reads. Check Stop target changes, unsupported clients, blank message, copy payload via `take_copy_request`, and confirmation before/at/after 4 s. Test stack traces, long level names, mixed log ordering, stale file replies, slash/Escape, null and out-of-range progress, cancelling and failed task commands. Capture both themes with synthetic active jobs.
4. **Parity additions.** Ship password and restart, then metadata and library editing, then plugin management and triggers. Exercise destructive operations only against disposable fixtures or a separately approved test server. Run `./check` (fmt, workspace clippy with warnings denied, workspace tests) and verify the running daemon build before live read-only smoke checks. The audit observed a port-7878 service conflict; confirm listener ownership before deployment. Do not restart or kill either process as part of Stage 1.
