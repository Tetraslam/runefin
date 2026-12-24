# Division 10: tetrapod ecosystem implementation blueprint

Stage 1, read-only audit of Runefin `0c7f033`, tetrapod `ec68245`, mal-sync `7797270` and omarchy-mal `7ec503c`. Paths below are relative to `crates/<crate>/src` unless qualified. Routes without an upstream service name belong to `runefind`. Proposed interfaces are implementation targets, not claims of live support.

## Delivery order and shared contracts

1. Establish one daemon owner, protect local mutations and secrets, then prove a user-authenticated Jellyfin `GroupJoined`. Provision Seerr and private Bazarr access separately. Don't block local picker work on those services.
2. Land the shared stream mapping and asynchronous result handling before changing playback, subtitle rescue or clip export. Centralize transport before wiring room picks, links and automatic skips.
3. Deliver vertical slices below with their CLI equivalents. Test against fixtures first, then two real clients. Never exercise a production request, public upload or MAL write in CI.

| Boundary | Ownership and failure contract |
|---|---|
| Daemon process | A debug daemon held 7878 while the service repeatedly restarted during the audit. In `runefind/main.rs`, acquire TCP before removing the Unix socket or starting catalog sync. Check the socket is stale and owned by this user before unlinking. Verify the service PID, listener and binary before live tests. A second launch must leave the first instance's socket usable. |
| Authority | `runefind/lib.rs::AppState` owns upstream clients, credentials and jobs. Keep the API-key client for catalog/admin, a distinct user session for SyncPlay. Remove permissive CORS in `api::router`, reject untrusted Origin/Host and require authenticated local IPC for privileged operations (owner-only socket or per-user local token for app/CLI). Keep playback proxy access narrowly scoped. Never expose keys in `/config`, events, child arguments, logs or API errors. Mask Seerr/Bazarr on read, preserve masked values on update, restrict admin token responses and disallow redirecting stored keys to arbitrary hosts. |
| Async operations | `runefin-app/client.rs::DaemonBridge` spawns concurrent calls with a 45 s timeout. Echo a request generation and target on reads; stale successes **and errors** must not replace current state. Serialize group intents before spawning. For long jobs use `202 {job_id}`, `GET /jobs/{job_id}` and typed SSE updates with `{job_id, item_id?, seq, state, result?, error?}`. Retain terminal results for a bounded interval, reconcile on reconnect and ignore duplicates. `AppState::emit` is lossy, not a receipt. Report interrupted jobs after restart; don't replay external writes. Never hold the database mutex over network or subprocess work. |
| Playback identity | Use `(item_id, media_source_id, load_generation)` for player effects, plus `group_id` and `playlist_item_id` for rooms. A new load invalidates marks, pending seeks and hot-load callbacks. The daemon owns group membership; `/playback/state` cannot overwrite it with a stale snapshot. |

### One track map for playback, rescue, progress and export

`PlaybackSnapshot.audio_index` and `.subtitle_index` currently hold mpv IDs. Jellyfin indexes are different. Of 1,053 catalog items with streams, 255 mixed external and embedded subs, external first. Counting every subtitle as embedded selects the wrong track.

- In `runefin-core/models.rs` derive a per-source `TrackMap`: `{kind, jf_index, embedded_ordinal?, external_ref?, mpv_id?}`. Embedded ordinals are zero-based **per kind**, excluding external streams. Use actual mpv track IDs after load; bind external IDs only after successful `sub-add`, never assume they precede embedded tracks. Keep off/unknown distinct. Invalidate mappings when the source changes.
- In `runefin-player/lib.rs` extend `LoadRequest` with `start_paused` and external descriptors; add `PlayerCmd::AddSubtitle {url,title,lang,select}`. On `FILE_LOADED` register sidecars via the loopback proxy, refresh the map, then set `sid`. Expose failures instead of silently selecting another track.
- Use both directions in `state.rs::ReadyToPlay`, `views/player.rs::popover_tracks`, `overlays.rs::track_picker_panel`, progress reporting, overrides and `trigger_clip_export`. Persist and transmit Jellyfin indexes, not mpv IDs. Reconcile active tracks by source/ordinal and stable metadata after a refresh.
- Test `[external sub, video, audio, embedded sub]`, two audio languages, selected external, failed add, off, missing and reordered indexes. Verify progress, picker and clip agree on the same track.

## 1. SyncPlay: make Jellyfin drive the player

**First gate:** the audited Jellyfin 12.0.0 server returned 400 on `/SyncPlay/List` via the daemon's server key. `client.rs` discards errors and toasts success, there is no command receiver, and `PlaybackSnapshot.syncplay_group_id` is never populated. A successful Join HTTP response alone does not establish membership.

### Session and wire contract

In `runefin-core/jellyfin.rs` add a user-authenticated client. Initiate `POST /QuickConnect/Initiate`, display only the approval code, poll `GET /QuickConnect/Connect?secret=…` with cancellation/expiry, then `POST /Users/AuthenticateWithQuickConnect {Secret}`. Verify returned user against the selected account and check group permissions. Keep the token daemon-only in an owner-only store (0600 file if necessary); redact the secret query. Logout/account changes cancel the actor and invalidate the session.

In new `runefind/syncplay.rs` run one actor per active session, held by `AppState`. Open Jellyfin `/socket` over TLS using the **same Authorization, Client, DeviceId and UserId** as REST. Add a direct TLS-enabled WebSocket dependency matching the lockfile. Answer `ForceKeepAlive` at half the advertised interval (`Data:60` → `{"MessageType":"KeepAlive"}` every 30 s). Parse typed envelopes with unknown variants, UTC fractional seconds and 10,000,000 ticks/s. Never confuse media item IDs with queue entry IDs.

| Jellyfin call | Payload / use |
|---|---|
| `GET /SyncPlay/List`, `GET /SyncPlay/{id}` | List and preview. 404 means absent or inaccessible. |
| `POST /SyncPlay/New`, `/SyncPlay/Join` | `{GroupName}` → group info; `{GroupId}` → possibly 204 even on denial. Register pending intent before POST so early events count. |
| `POST /SyncPlay/SetNewQueue` | `{PlayingQueue:[itemId], PlayingItemPosition:0, StartPositionTicks}`. Resolve a series to a playable episode first. |
| `POST /SyncPlay/Unpause`, `Pause`, `Stop`, `Leave` | Empty body under `/SyncPlay/`. `Stop` affects everyone. |
| `POST /SyncPlay/Seek`, `NextItem` | `{PositionTicks}` or `{PlaylistItemId}` respectively. |
| `POST /SyncPlay/Buffering`, `Ready` | `{When,PositionTicks,IsPlaying,PlaylistItemId}` from actual player state in server time. |
| `POST /SyncPlay/Ping`, `SetIgnoreWait` | `{Ping}` in integer ms; `{IgnoreWait}` boolean. |

Sample `GET /GetUtcTime` using client send/receive `t0,t3` and response `RequestReceptionTime,ResponseTransmissionTime` as `t1,t2`. Offset = `((t1-t0)+(t2-t3))/2`; delay = `(t3-t0)-(t2-t1)`. Take three initial samples 1 s apart, then every minute, keep the lowest delay of eight and report Ping. Convert server deadlines to local monotonic scheduling, recalibrating after suspend/reconnect.

### Actor → app → engine

1. `Disconnected → Connecting → Idle → Joining → Joined`. Wait for `SyncPlayGroupUpdate.Data = {GroupId,Type,Data}` matching `GroupJoined`; handle `GroupDoesNotExist`, `LibraryAccessDenied`, `NotInGroup`, timeout and `GroupLeft` explicitly. Update participants/state on `UserJoined`, `UserLeft`, `StateUpdate`. Only confirmed membership sets the snapshot and success toast. On disconnect pause, cancel old deadlines, reconnect and attempt rejoin; clear membership if the last guest's departure deleted the room.
2. Keep `/syncplay`, `/new`, `/join`, `/leave`, `/play`, `/pause`, `/seek` under the current SyncPlay prefix. Add `GET /syncplay/state`, `POST /syncplay/queue`, `/syncplay/player-event` and explicit group-stop/next intents. Return distinct auth, permission, not-found and timeout errors. Emit `syncplay.state` and `syncplay.command` with session epoch, monotonic sequence, queue identity and timing. On gap/refetch use authoritative state including current queue, desired position and last valid command. Reject old epochs, duplicate emissions and wrong playlist IDs; a corrected queue can reuse `LastUpdate`.
3. `PlayQueue` loads the specified item **paused** at the supplied ticks, including positions ≤1 s. In `runefin-player/ffi.rs` expose `PLAYBACK_RESTART` (21); report file-loaded, seeking, cache stall, EOF and generation to `lib.rs`. Send one `Ready` only after matching load/seek restart, no outstanding seek/stall and measured position within 500 ms. `snapshot.buffering == false` alone is insufficient. An actual stall sends one `Buffering`, recovery one `Ready`. On load failure or local exit set `IgnoreWait:true` promptly, then leave or recover and re-enable waiting. Jellyfin 12.0 can wait indefinitely.
4. Decode `SyncPlayCommand.Data = {GroupId,PlaylistItemId,When,PositionTicks,Command,EmittedAt}`. Schedule in the engine thread, not at the next paint. `Unpause` starts at `When`; if late, seek to target plus elapsed server time before resuming. `Pause` pauses at deadline and aligns position. `Seek` pauses, seeks and enters the readiness cycle. `Stop` cancels pending commands and unloads. Clamp valid ranges and handle unknown runtime without seek loops.
5. Route keyboard, scrubber, skip buttons, PiP, CLI/SSE remote controls and next-item decisions through `App::transport` in `state.rs`, `main.rs` and `views/player.rs`. Solo calls mpv; grouped sends one serialized server intent and waits. Server effects bypass intent dispatch. Disable local auto-skip, independent autoplay and speed changes while joined (1×); debounce repeat unpause. Local close must not send group Stop. Restore solo preferences on leave.
6. `views/syncplay.rs`: show connection, pending, joined participants, waiting and actionable error states. Copy confirmed `GroupId` with a copy button; accept pasted dashed or compact UUIDs, normalize to 32 hex, preview then Join. Share ID only, never credentials. Explain same-server account and last-member expiry.

**Proof:** fake HTTP + socket with matching session headers, early/late join events, 204 followed by denial, stale queue, loss/rejoin, keepalive, duplicate seek and failure release. Engine test paused loads and exactly one Ready per generation. Live: Runefin and jellyfin-web on different accounts, late join, pause, seek, throttled stall, local close, killed socket. Record measured position skew after recovery. Quick Connect completion, user permission, proxy upgrade and actual skew remain unproven.

## 2. Room night: fetch watched history once, filter locally

Live sample: eight users, all marked hidden, 59 self-unwatched movies. One friend's history took 1.2–1.4 s versus ~10 ms locally. `post_room_filter` silently returned all 59 for an unknown user. Never present partial exclusions as safe picks.

- `runefind/api.rs`: expose `GET /room/users` projecting only `{id,name}` from the same Jellyfin list as `/admin/users`. Exclude disabled users and self by ID, **not** hidden profiles. Avoid admin overview. Extend `POST /room-filter` with selected IDs; retain legacy CLI usernames via validated resolution. Reject unknowns with 400, unavailable selected history with 502. No guests must work offline. Page `fetch_user_played_ids` beyond 2,000 with bounded parallelism across guests, constrain to movies and union played IDs. Don't claim series support until series history is defined. Query `db.rs::room_night_filter` once after network work, excluding own and all selected users' played titles.
- `client.rs`/`state.rs`: add `FetchRoomUsers`, `RoomUsers`, `RoomFilterResults {generation, user_ids, items}` and matching failures. Store selected IDs as a set, uncapped `room_pool`, optional cap, loading/error and selected item ID. Fetch users, rooms and pool on `navigate(Route::SyncPlay)` and `RUNEFIN_SCENE=syncplay`. Chip changes refetch the pool with `movies_only:true`, `max_runtime_mins:null`, `exclude_anime:false`. Keep prior posters dimmed and non-actionable until matching results arrive. Retry on failure; never clear a missing guest silently.
- `views/syncplay.rs`: replace CSV and Find with wrapping, labeled, clickable user chips keyed by ID. Segmented `< 90m`, `< 2h`, `< 2.5h`, `Any` plus 45–240 min slider in 5 min steps, independent Any state. Pure `room_match`: `cap == None || (runtime_secs > 0 && runtime_secs < cap*60)`. Keep CLI `--max-mins` inclusive for compatibility. Label the genre filter “Exclude animation”, since `Animation` excludes more than anime. No network on cap/filter edits. Preserve selection by ID else clamp, distinguish empty/loading/failure.
- Reuse `card_art_spec(item,false)` and `request_artwork`, visible-first bounded prefetch beyond 16. Clear `artwork_inflight` on `ArtworkFailed` and retry with backoff. Share `poster_grid`/`card_at_width` focus and selection rules for `"room"` and `"lib"`, one column calculation accounting for peek, scroll selected row into view. Generalize library peek and route its detail replies by item and view.
- In `selected_item_id`, `move_selection`, `open_selected`, shortcut guards and hints: arrows/hjkl move, Space plays focused poster even with PiP, Q queues once per intentional press, V peeks, Enter opens detail. Text entry consumes shortcuts; Tab-focused chips keep normal activation. Grouped Play uses `SetNewQueue`; label Q as personal queue unless implementing group enqueue explicitly.

**Proof:** add `runefind/tests/api_tests.rs` cases for offline, unknown, upstream failure, pagination, disjoint guest histories and self. Test 89:59/90:00/unknown, stale A→B→A replies, retry, peek width and keyboard focus. Snapshot `RUNEFIN_SCENE=syncplay`; baseline counts 8/32/46/59 are observations, not permanent assertions.

## 3. Seerr requests and Bazarr subtitle rescue

### Deployment gates

| Service | tetrapod evidence and origin | Access from laptop |
|---|---|---|
| Seerr 3.4.1 | `provision/bin/media-provision:229–236`: `/opt/tetrapod/seerr/settings.json` → `.main.apiKey`; `http://127.0.0.1:5055/api/v1`, `X-Api-Key` | `https://seerr.tetraslam.world/api/v1/status` 200; search lacked credentials. |
| Bazarr 1.6.0 | `provision/bin/bazarr-provision:4,17`: `/opt/tetrapod/bazarr/config/config.yaml` → first `apikey:` (verify `auth.apikey` on host); `http://127.0.0.1:6767/api`, `X-API-KEY` | `https://bazarr.tetraslam.world/api/*` redirected to Authelia. Private route timed out across different tailnets. |

These are provisioning paths, not a live key read. Provision missing `op://Agents/SEERR_API_KEY/credential` and `op://Agents/BAZARR_API_KEY/credential` through the secret owner. Resolve configured value, environment, then `opa` off the worker thread; cache per configuration and invalidate on rotation. Prefer private authenticated access to Bazarr. **No public Caddy bypass without approval**: copying `provision/caddy/Caddyfile:53–58` for `/api/*` would expose even unauthenticated ping. Reject login redirects/HTML rather than treating them as empty results. Test authenticated reads before enabling writes.

### Seerr

- `ecosystem.rs::seerr_search` → `GET /api/v1/search?query=…`. Run `/seerr/search` separately from local `/search`; debounce ~250 ms, tag by query generation. Remove silent `unwrap_or_default` on combined search; return local hits and optional remote error. In `commands::items` retain query aliases for alternate-title/director matches. Render remote rows in palette and library empty state, with unavailable, pending, available, blocklisted (6) and deleted (7) distinguished.
- In `commands::run` and daemon validate media type and positive TMDB ID. Disable inappropriate requests and deduplicate in flight by `(mediaType,mediaId)`. `seerr_request` → `POST /api/v1/request {mediaType,mediaId,is4k:false}` plus `seasons:"all"` for TV. 201 marks pending, 202 means no requestable seasons, 409 refreshes duplicate status, 403 shows sanitized permission/quota/blocklist reason. On ambiguous timeout recheck status before retrying.

### Bazarr

1. `B` outside text entry and “Find English subs” in player tracks/detail dispatch `DaemonReq::SubtitleRescue(id)` for active media or detail `play_target_id`; CLI `runefin subs rescue <id>`. `POST /items/{id}/subtitles/rescue` returns 202, coalesces repeated requests per item, publishes `subtitle.rescue` with job state and index. Show searching, ready, not found or failed. Never report “downloaded” on submission.
2. `ecosystem.rs::bazarr_resolve` builds `BazarrTarget::Movie{radarr_id}` or `Episode{series_id,episode_id}`. Page `GET /api/movies`, `/api/series`, `/api/episodes?seriesid[]=N`. Match normalized paths (`/media/…` ↔ `/srv/media/library/…`); fall back to movie IMDb or series TVDB plus season/episode. Reject ambiguity. Capture existing subtitle paths before the write.
3. `PATCH /api/movies/subtitles` with `radarrid`, or `/api/episodes/subtitles` with `seriesid,episodeid`; both include `language=en,forced=false,hi=false`. 204 queues work without a job ID. Poll movie or `/api/episodes?episodeid[]=N` with bounded backoff for a new matching `subtitles[].path`; expire as `not_found`, distinguish network failure.
4. `jellyfin.rs::refresh_item_streams` with `MetadataRefreshMode=Default&ImageRefreshMode=None&ReplaceAllMetadata=false`, **not** admin full replacement. Poll `fetch_item` until the matching stream appears; retain cached `library_id`, `library_name`, `is_youtube` on upsert. Resolve server-approved subtitle delivery behind `GET /proxy/subtitle/{id}/{index}` for the selected source. Verify upstream URL and response content on v12 before enabling hot-load.
5. Refresh detail. If still playing that generation, `AddSubtitle`, select after acknowledgment and save an item-only override (`series_wide:false`), preserving audio. If playback changed, leave the new item alone. A downloaded file that Jellyfin has not indexed is a distinct retry-refresh state, not another PATCH.

**Proof:** stub both services including redirect, redaction, all Seerr response cases, duplicate presses, exact PATCH fields, path/ID fallback, timeout, metadata survival and stale hot-load. Live authenticated rescue and subtitle proxy delivery remain unproven.

## 4. SponsorBlock, MAL review and desktop handoff

### SponsorBlock

`ecosystem.rs::extract_youtube_id` already handles all 28 audited `yuyuslivestreamdiary` items via lowercase `provider_ids["youtube"]`. Add that fixture with `…/Season 2025/s2025e100300 - i just discovered taxes.mp4`, no bracketed ID. Validate 11 URL-safe ID characters before bracket fallback. One empty response is not channel-wide evidence of skips.

Change `fetch_sponsorblock_segments` to a result: 404 means empty; distinguish timeout, 429, 5xx and invalid JSON. Parse finite nonnegative increasing ranges in a pure helper, preserve source/category and merge with Jellyfin segments without double seeks. Cache by video ID including short-lived empty responses, respect rate limits. In `api.rs::get_item_segments` retain Jellyfin results on provider failure. Remove segment fetch from the blocking `DecideTracksAndPlay` join; apply late data only to the same load. In `App::poll`, test `source == "sponsorblock"` before Intro/Outro settings and suppress automatic seeks in rooms. Test malformed IDs, category mapping, overlapping ranges, disabled toggle and delayed results.

### mal-sync

`run_mal_sync(true)` currently invokes `--dry-run`. Never reinterpret old `/mal/sync {apply:true}` as permission to write. Keep legacy preview semantics with a deprecation notice; expose explicit fetch, review, preview and confirmed apply in Settings and CLI.

| Action | Daemon contract in `mal_sync_dir` |
|---|---|
| `POST /mal/fetch` | Background `uv run mal-sync fetch --source jellyfin`. Preserve existing Crunchyroll entries. |
| `GET`, `PATCH /mal/review` | Read `review.json` with revision. Edit only `include` and `mal_id` by `(source, {source}_id, season_title)`; missing source means `crunchyroll`. Preserve unknown fields via JSON values. Reject stale revisions/ambiguous keys. Atomic sibling temp + rename. |
| `POST /mal/preview` | Snapshot reviewed bytes, hash them, run `uv run mal-sync apply <snapshot> --dry-run`. Display full sanitized changes and unresolved rows, including exit 2. Store successful preview revision tied to account and job. |
| `POST /mal/apply` | Require explicit confirmation and matching successful preview hash. Recheck current bytes, return 409 on edits. Run `uv run mal-sync apply <same immutable snapshot> --yes` once; consume confirmation. Show partial failures and reconcile before retry. |

Serialize file actions per directory; detect external edits and never apply mutable bytes after validation. Explain that all included sources participate and the furthest progress wins for shared MAL IDs. The audited file had 161 legacy rows, no Jellyfin mapping. Use a fake `uv` for tests: preserve fields, no auto-apply, dry-run flags, hash race, concurrent fetch, foreign Origin and nonzero exit. No real MAL write was tested.

### `runefin://play/<id>`

- `contrib` desktop integration already launches `runefin-app %u`; `main()` ignores the URI. Add shared `runefin-core/deeplink.rs::parse` for `play/<id>?at=…`, `item/<id>` and `admin` under the exact `runefin` scheme. Reject missing/invalid IDs, extra components, negative/nonfinite timestamps and foreign schemes. Do not turn an admin link into a mutation.
- In `runefin-app/main.rs` register `rune::url_schemes(["runefin"])` before `single_instance("world.tetraslam.runefin")`; bind `on_open_url` to `App::open_deeplink`. Verify initial argv delivery as well as second-launch forwarding; consume the initial URI exactly once. Exclude headless/script/snapshot invocations before instance acquisition. Focus main, navigate or `play_item(id,at)` through the shared transport. Show item lookup failures. `runefin open` validates and spawns `runefin-app <uri>` without a shell; unacknowledged `/playback/command` broadcasts currently vanish when closed.
- Separate repo `~/Programming/omarchy-mal`: `mal_queue.py::watch_history` emits `jellyfinId` alongside the existing URL. `Panel.qml::watch()` opens the custom URI when registered, otherwise retains web/Crunchyroll fallback. Prefer an exact episode mapping for season-specific MAL entries. A series ID resolves via `Db::item_detail` to next in-progress/unwatched across the series, not necessarily MAL's next episode. Show a chooser/detail on ambiguous seasons rather than guessing.
- Test direct CLI argv and `xdg-open` cold and warm: one focused window, one play, correct offset. Test malformed URI, no handler, missing item and ambiguous numbering. Verify a Jellyfin fetch produced bridge IDs before testing the plugin.

## 5. Clips: `[` → `]` or `}` → Zipline

`trigger_clip_export` hardcodes no subtitles; `ecosystem::export_clip` merely omits `-sn` when burning. This produced no visible subtitles. A measured 8 s HTTP burn took 41 s, close to the bridge timeout.

1. `main.rs`/`state.rs`: `[` marks in for the current load, `]` exports clean and uploads, `}` (Shift+]) burns the active primary subtitle and uploads. Add hints in `overlays.rs`. Validate finite `0 ≤ start < end ≤ duration` when duration is known, enforce a bounded length and reject burn with subs off. Capture current source, mapped audio and subtitle indexes and signed delay at keypress. Clear marks on accepted dispatch and item/load change; stop `poll` restoring old marks. A rejected end must not persist.
2. Extend `ClipExportRequest` with defaulted `audio_index`, `sub_delay_secs` and source identity; retain `subtitle_index` as Jellyfin index. Add CLI `--audio-index`, `--subtitle-index` and delay. Keep synchronous `/clips/export` for legacy clients, add job mode for app/CLI (e.g. `?async=true`). Return `ClipExportResult` plus optional `upload_error`; don't repeat export/upload on client timeout.
3. `api.rs::post_clip_export`: accept item IDs, never caller URLs. Use completed readable offline file, else configured loopback `/proxy/stream/{id}` with Range support. No `direct_stream_url` in argv/stderr. For clean exports map `0:v:0` and `0:a:A` explicitly (`A` embedded audio ordinal), handle silent sources, `-sn`, encode existing x264/AAC. Use per-job private temp directories, generated filenames, bounded process runtime, cleanup on all exits and atomic publish after success.
4. Resolve the selected subtitle through `TrackMap`, not raw Jellyfin index. Unknown or unsupported tracks fail explicitly before upload. For external text stage the selected proxy file privately and align its original timestamps; offline requires a cached sidecar. Never substitute another subtitle. Test sidecars independently before advertising support.

### Burn pipeline for `ecosystem.rs`

Use a pure argv builder, no shell interpolation. For embedded text define `T=start`, `D=end-start`, `d=sub_delay_secs`, `P=min(T,30+abs(d))`, `S` embedded subtitle ordinal. Stage the bounded input window to avoid scanning the HTTP source twice. Preserve fonts and original timestamps. Representative argument templates (evaluate numeric expressions before spawning):

```text
-ss {T-P} -to {end+abs(d)} -copyts -i INPUT
  -map 0:v:0 -map 0:a:{A} -map 0:s:{S} -map 0:t? -c copy -f matroska win.mkv
-seek_timestamp 1 -ss {T} -copyts -i win.mkv -map 0:v:0 -map 0:a:0
  -vf "setpts=PTS-({d})/TB,subtitles=win.mkv:si=0,setpts=PTS-({T-d})/TB"
  -af "asetpts=PTS-({T})/TB" -t {D} <encoder flags> out.mp4
```

Text timing including a cue crossing the in-point and +2 s delay was exercised. Validate `mov_text` conversion to ASS separately. For PGS/DVD bitmap tracks decode with preroll; offset subtitle PTS by delay, scale canvas to video dimensions preserving aspect ratio, overlay bottom-centered with `eof_action=pass`, trim video/audio to `[P,P+D]`, reset both timelines. A 1080-line canvas on 1920×800 cropped text without scaling. PGS video was exercised; bitmap audio/delay, long preroll cues, HDR color, sidecars and completed offline media still require fixtures. Fail visibly where unsupported.

### Upload and clipboard

Invoke configured `zipline_cmd` with the finished local path as one argument. Verify service PATH and writable `/tmp/opencode` for the script's >45 MiB path. Require successful exit and a parsed HTTPS stdout URL with exact host `i.tetraslam.world`, no credentials and nonempty file path. On failure retain local output and show path plus sanitized reason. Local-only success must not claim upload.

On `DaemonResp::ClipExported` in `App::poll`, consume the matching job once. Use `tx.copy_then` (completion-aware `tx.copy`) with the validated link. Show “Clip link copied” only after success; on Wayland focus loss offer manual Copy. Attach an Open action to the URL toast via `ToastOverlay::on_action` in `main.rs`, looking up the validated job URL before `tx.open_url`. The clickable action pill is sufficient; no toolkit fork. Never copy or open arbitrary stderr.

**Proof:** two-language fixture with a cue spanning the in-point; assert pixels, duration, audio and positive/negative delay. Test early start, no track, bitmap scaling, mixed indexes, missing offline fallback, no secrets, timeout and cleanup. Stub Zipline success, nonzero, hostile host and junk stdout. Exercise mark reset, copy rejection, toast click and reconnect without duplicate clipboard writes.

## Release check

Run `./check` (format, workspace clippy with warnings denied, workspace tests), including `crates/runefind/tests/api_tests.rs`. Then exercise one combined flow: two users filter posters, create/share/join, play a pick, stall and recover, rescue a subtitle, export a subtitled clip, verify the copied link and leave without stopping the peer. Separately run a Seerr request and MAL preview only with approved accounts; gate external writes and uploads on explicit intent. Record server versions, selected IDs, elapsed time and failures without secrets. Stage 1 did not run this acceptance pass.
