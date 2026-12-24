# Division 11: Runefin CLI and playback control

Stage 1 blueprint against `0c7f033`. All paths below are under `crates/` unless noted. Findings are from five read-only audits; proposed routes, tests and behavior are not implemented.

## Contract and ownership

One CLI invocation produces one terminal result. A local control succeeds only after the intended player confirms the effect. A cast can confirm dispatch to Jellyfin, never TV playback. A durable offline edit can confirm local commit, never imply upstream sync. Print those distinctions in both modes.

| Unit | Authority and lifecycle | Failure boundary |
|---|---|---|
| Local command | `runefind` owns one attached app epoch and bounded pending requests; the app owns navigation and mpv owns playback | No subscriber, stale epoch, failed load, timeout or lost reply must never print “playing”. Never automatically retry a toggle, seek or next. |
| Remote action | Resolve one fresh Jellyfin session per request, even for ID inputs | Zero or multiple viable targets: no POST. A successful POST is only `sent`. |
| Library mutation | Current server/user's SQLite transaction plus durable pending intent; Jellyfin confirms sync | A late reply cannot erase a newer change. Season downloads are per episode, not an all-or-nothing batch. |
| Agent output | CLI owns stable DTOs, not arbitrary daemon responses | Parse and validate before emitting. Secrets, request bodies and raw upstream errors stay out of output. |

Design for the observed shapes: 71 movies produced 781 KB of JSON, home 358 KB, one series had 176 episodes, six remote sessions were idle and none controllable. One local snapshot claimed active playback 19 minutes after the app disappeared. Do not infer readiness from the last frame, SSE subscriber count or a successful HTTP write.

## P0: containment and truthful results

1. **Redact before rendering.** Live `admin overview --json` included plaintext `api_keys[].access_token`. `runefin-cli/src/main.rs:989,1088` must project key metadata only for overview and `admin api-keys`, in both modes. Never echo passwords, revocation paths, URL credentials or auth headers in diagnostics. Treat logs as sensitive, exclude raw log bodies from overview, and sanitize explicit log reads. Make key creation's secret output explicit and one-time; prefer stdin for password/token inputs. `runefin-app/src/views/admin.rs:500-537` currently keys confirmation and revocation by token: migrate it to daemon-owned opaque handles before removing tokens from the shared DTO. Do not paste existing output into fixtures. Review prior captured logs for exposure and rotate exposed keys with the owner.
2. **Protect control before enabling launch or uploads.** `runefind/src/api.rs:122` permits cross-origin requests; a foreign preflight returned `*`. Remove permissive CORS, reject browser `Origin` on native control/admin routes including bodyless POSTs, validate loopback Host/peer and separate Unix-socket transport. Test existing artwork/stream consumers. These checks are not local authentication: require owner-only IPC or a per-user credential from a mode-0600 runtime file for privileged commands, player attachment, state and ack. Never send that credential to arbitrary `--daemon` destinations or via SSE URLs. Coordinate rollout with app and daemon owners. Never accept a launch executable, upload command or capture path from HTTP.
3. **Single daemon owner.** Live checks found a debug daemon holding TCP `:7878` while the user service repeatedly failed and unlinked its Unix socket. `runefind/src/main.rs:38-55`: claim TCP before sync or socket cleanup; refuse to unlink a live socket, clean up only the owned socket on exit. Verify the owning process before an operator restores the user service. Stage 1 changed neither process.
4. **Fail closed.** `main.rs:320-380,624-660,698-739`: remove `unwrap_or(Null)` on successful malformed responses, fallback search on arbitrary GET errors and ignored preference write results. `runefind/src/api.rs:314,516` should return structured 404s. `tracks decide` can invoke a paid provider and persist a miss; add `--cached-only`, returning `cache_miss` without either side effect.

## CLI implementation and output

Split `runefin-cli/src/main.rs` into `args.rs` (global options and command enums), `api.rs` (one typed request path for GET/POST/DELETE), `output.rs` (safe error and human/JSON rendering), `resolve.rs` and command-family modules. Keep the executable as parse → run → emit once → exit. Keep `--daemon` above `RUNEFIN_DAEMON_URL` above config, trim trailing slashes and encode each path segment once. Set separate connect and operation deadlines; the CLI deadline must exceed daemon attach + execution deadlines. Surface the failed phase.

**Choose one stream convention across all leaves.** Preserve successful `--json` roots below, including arrays. One UTF-8 JSON document with trailing newline on stdout, no banners, no progress. No mandatory success wrapper. On failure stdout is empty; under `--json` stderr contains exactly one document, for example:

```json
{"error":{"code":"ambiguous_session","message":"2 devices match tv","status":409,"retryable":false,"candidates":[{"id":"s1","device_name":"TV 1"},{"id":"s2","device_name":"TV 2"}]}}
```

`status` is nullable for local failures. Add `request_id`, `hint` and `partial` only when applicable. Never stringify an upstream body into `message`. Map daemon `{code,error,candidates?}` into this shape. Preserve exit 0 for success/help/version, 2 for parse/validation, 1 for execution, transport, malformed reply, partial mutation or timeout. A timeout after dispatch is `outcome_unknown`, not a safe retry. Detect global `--json` before fallible parsing (respect `--`); help/version remain text. Human errors go to stderr with one corrective action. Validate successful DTOs, including required fields; permit empty 204 only for declared no-content actions, translating to `{ok:true}`. Preserve pipe handling.

### Verified read surface

The installed CLI returned exit 0 and parseable JSON for each of these commands, tested with and without `--json` against the debug daemon. `tracks decide` used a cache hit. Failures tested today return unstructured stderr. The following are implementation deltas, not promises about current output.

| Verb | Current JSON root | Required change |
|---|---|---|
| `status` | `{health,playback}` | Include sync time, configured flag, attached/live, state age and stale reason in text and JSON. Never show stale playback as active. |
| `home` | `{hero,continue_watching,next_up,recently_added,queue,libraries,last_sync_epoch_ms,offline_mode}` | Print queue and full reusable IDs. Add `--compact` for summary rows across shelves. |
| `list [target]` | `MediaItem[]` | `--unwatched` and explicit `--sort` currently ignored on continue/next-up/recent. Filter before ordering and pagination; preserve native shelf order when omitted. Enum `title,recent` (alias `date`), `year,runtime`; reject others. |
| `search QUERY [--seerr]` | `{local,seerr}` | Reject blank queries. Distinguish empty results from failed optional search via `seerr_error` and a human warning. Explicit `seerr search` failure exits 1. |
| `show ID` | `{item,seasons,episodes,next_episode,track_decision,similar}` | Render promised chapters, credits and decision. Show episode count and truncation, add `--all` for text; keep full JSON by default. |
| `tracks decide ID` | `TrackDecision` | Render `audio=default sub=off` or numbers, not debug enums. On series-cache hits return requested `item_id`, separate source ID and verify stream compatibility. |
| `sessions` | `RemoteSession[]` | Full ID, device, client, user, remote capability, idle/paused/playing, series/episode, position and actual play method if known. Add `--controllable`. |
| `admin overview` | `{server,sessions,transcoding_count,libraries,users,tasks,plugins,api_keys,logs}` | Safe summaries only. Print library/task counts and per-section `errors`; unavailable is not empty. |
| `room-filter` | `MediaItem[]` | Resolve every username or fail. Propagate upstream failure. With `--max-mins`, exclude unknown runtimes and reject nonpositive/nonfinite limits. |

Across `list`, `search`, `room-filter`, `person`, `studio`: support `--limit 1..500`, `--offset >=0` and `--compact` without silently truncating legacy defaults. Project `{id,name,item_type,year,series_name,season_number,episode_number,runtime_secs,played,position_secs}` where applicable. Use stable ID ties and print full IDs plus `Series SxxEyy` in text. Never make users copy today's unusable 8/10-character IDs. Preserve existing search default 25. Document units (`*_secs`, `*_ms`, bytes) and absent vs null.

Validate nonempty targets for `play`, person/studio and searches. Share `resolve_item` with cast and season download: exact ID, only on 404 try case-insensitive exact title then unique typed search match. Never pick the first FTS hit or infer uniqueness from a one-row page. Return candidates on ambiguity. Validate finite numbers before serialization, `0 <= start < end` for clip and nonnegative `--at`. Accept `seek -10`, `seek +15`, `cast tv seek -5`, `tracks sub -1`, `tracks secondary-sub -1`, `play ID --sub -1`, `tracks sub-delay -0.5` directly. Signed seek is relative; unsigned absolute. Allow negative argument tokens only on those inputs; `-1`/`off` means subtitle disable, not arbitrary negative indexes.

## Local app: replace broadcast success with acknowledgment

Today `api.rs:656-662` emits `playback.command` and returns success even without a listener. `contrib/runefin.desktop` invokes `runefin-app %u`, but app startup lacks URL and single-instance hooks. `state.rs:974` publishes active snapshots only. The daemon cannot infer a command was applied.

### Shared protocol and lifecycle

1. Add `runefin-core/src/{control,deeplink,tracks}.rs`. Keep wire `cmd` tags (`play`, `navigate`, `pause`, `resume`, `toggle`, `stop`, `seek_absolute`, `seek_relative`, `sub_seek`, track/device setters, `screenshot`). Validate payloads as a tagged enum. Add protocol capability to `/health`. Keep `POST /playback/command` as the front door; convert requests to `{id,instance,epoch,deadline_ms,command}`. Use UUID request/instance IDs, a daemon-issued epoch per attach and monotonic internal deadlines. Never broadcast a second copy.
2. `runefind/src/player_hub.rs` in `AppState`: authenticated `/events?role=player&instance=…` owns one bounded private command channel. Normal `/events` remains observational. Return epoch in a ready event. Attach only when the app bridge and engine can consume commands. Reject another live instance; reconnect of same instance retires the previous epoch. Keep `(id,instance,epoch) → reply sender` plus deadline under the same lock as session selection and nonblocking enqueue. Release the lock before waiting. Reject overflow with 503 `player_busy`. Remove pending entries on every terminal path, including cancellation. No replay across epochs.
3. `POST /playback/ack` takes `{id,instance,epoch,ok,state?,result?,error?}`. Match all three identifiers; expired/duplicate replies get 410. Return `{ok:true,request_id,applied:true,playback?,result?}` only after a matching success. Reject idle/no player with 409, engine rejection 422, disconnect 502 `player_lost`, launch failure 503, deadline 504. Disconnect cleans only its epoch, invalidates state/devices and fails pending calls. Check expiry again at app execution; deduplicate recent IDs. A late completion must not complete a newer request.
4. `runefin-app/src/client.rs` must buffer SSE bytes across chunks before UTF-8 decoding, detect stream loss and reconnect. Send instance/epoch/sequence with `/playback/state` and device updates. Publish immediately on stop, load failure and transition to inactive. Heartbeat at 1 s even paused/idle; use daemon receipt time, expire after 5 s without updates. Ignore old sequence numbers. On quit flush final progress and inactive state with a bounded wait. `GET /playback` retains snapshot shape with live metadata.
5. In `state.rs` carry request ID through lookup, `DecideTracksAndPlay`, `ReadyToPlay` and engine load. In `runefin-player/src/lib.rs` add an optional result channel to engine messages while retaining UI fire-and-forget. Return errors for every lookup, engine call and `END_FILE` failure. Serialize in-flight loads/seeks or correlate events to the correct generation. Never resolve a new load with the old file's event.

| Action | App absent | Completion condition |
|---|---|---|
| `play`, `open runefin://play/ID?at=120`, playable `next` | Launch once | Matching `FILE_LOADED`, requested start and track settings applied or an explicit partial failure |
| `open runefin://item/ID`, `open runefin://admin` | Launch once | Requested route set and foreground requested |
| `pause/resume/toggle`, track, delay and device changes | No launch | mpv success and observed state readback; same-state pause/resume is a no-op |
| `seek`, `rewind-line`, `forward-line` | No launch | Matching `PLAYBACK_RESTART` or explicit no-op/error. `sub_seek` uses `dir:-1/+1`; reject no usable cues. Update HUD from the new cue. |
| `stop` | No launch | Engine stopped and inactive snapshot accepted |
| `audio-devices [list]`, `tracks list`, `screenshot` | No launch | Fresh devices or active media as required; stale is not an empty list |

### Launch and deeplinks

Use one daemon-side launch lock, recheck attachment under it, start a fixed trusted `runefin-app` in a separate user graphical unit via `systemd-run --user --collect --quiet --slice=app-graphical.slice --unit=runefin-app-<uuid> -- <absolute-bin>`. No shell, URI or user-provided arguments. Hold the command until authenticated ready, not a sleep. Initial budgets: 10 s attach, 15 s load, 5 s simple controls, 10 s capture; measure before freezing. No launch for casts. If the daemon is unavailable, give a user-service hint, never start a competing daemon.

At pinned Rune `080b627`, register the `runefin` scheme, non-headless `single_instance("world.tetraslam.runefin")`, `on_open_url` and `on_quit` in `runefin-app/src/main.rs:652-669`. Route initial and forwarded URLs through the same parser as CLI `open`. A desktop link dispatches once through the ready bridge; do not recursively launch via the scheme handler. Require `runefin` scheme, allowlisted hosts and exact path arity; decode once, reject empty/extra segments, encoded separators, credentials, ports, fragments, duplicate or unknown parameters and invalid `at`. Only `play` accepts `at`. Navigation must not invoke admin mutations.

`/queue/next` currently pops before send (`api.rs:795-811`). Serialize next/reserve the head by entry ID, release DB lock, dispatch play and delete only that ID after successful load. Keep it on failure; report uncertain outcome on lost ack. `queue next` empty returns `{empty:true}`; `next` may fall back to current item's `next_episode`, else `nothing_next`. Use the same coordinator from UI and CLI without a recursive next event.

### Track and device identity

`tracks list` reads fresh `/playback` and emits `{item_id,tracks:[…]}`. Parse mpv `track-list` into a private `MpvTrack`, convert to shared snake_case `LiveTrack {mpv_id,kind,jellyfin_index?,title?,lang?,codec?,channels?,selected,main_selection?,default,forced,external,hearing_impaired?,ff_index?}`. Print both IDs and primary/secondary selections. Clear on load/stop. Refresh after selection and track-list changes.

Preserve live `tracks audio|sub|secondary-sub N` as mpv IDs by kind. `play --audio/--sub`, saved preferences, remote casts and Jellyfin progress use Jellyfin indexes. Label this in help and DTOs. Bind live changes to the active item/load generation. `--item-id` must match before changing anything. Convert through a shared bidirectional map in `state.rs:846-859`, `player.rs:1010-1035`, `overlays.rs:461` and progress reporting. Prefer verified stream identity for the same media source; ordinal fallback only when embedded streams of the kind match in count/order, excluding external files. Never guess an ambiguous mapping. External subtitles preceded internal ones on 255 items; until explicitly loaded, report `track_unavailable`, never silently disable subs.

For `/tracks/{id}/override`, merge only present fields transactionally: omitted preserves, `null` clears, number selects. Preserve existing series scope when requested and document it. Validate mapping before dispatch, persist after confirmation, report `partial:{applied:true,saved:false}` on write failure. Same for `/prefs/sub-delay/{id}`. `audio-devices` must enumerate on init, observe changes even at equal count, validate device ID and share UI persistence/audio-policy updates.

## Remote sessions and TV control

```text
runefin sessions [--controllable]
runefin play "Arrival" --session "Fire TV" --at 120 --audio 2 --sub 4
runefin cast <target> play <id-or-title> [--at S] [--audio N] [--sub N|off]
runefin cast <target> pause|unpause|resume|toggle|stop|next|prev
runefin cast <target> seek <seconds-or-signed-delta>
runefin cast <target> volume <0..100|up|down|mute|unmute>
runefin cast <target> tracks
runefin cast <target> audio <N>
runefin cast <target> sub <N|off>
runefin cast <target> message <header> <text>
```

`runefin-core/src/sessions.rs`: pure resolver, used by all `/cast/{target}/…` daemon handlers. Trim, reject blank, match in tiers: full ID, exact device, exact user, then all case-folded words across user/device/client. Stop at the first nonempty tier. Filter controllable sessions there; never silently retarget an exact offline device. Require one viable match, **do not break ties by playing state or recency**. Return 404 `session_not_found`, 409 `not_controllable` or `ambiguous_session` with safe candidate IDs and labels. Fetch sessions once per action. Never trust a cached CLI list.

Extend `RemoteSession` and `parse_session` with `SupportedCommands` and optional `PlayState` fields `VolumeLevel`, `IsMuted`, `AudioStreamIndex`, `SubtitleStreamIndex`. Keep unknown distinct from false. `api.rs:986-1045` resolves targets before forwarding to `runefin-core/src/jellyfin.rs`:

| Route | Wire behavior |
|---|---|
| `POST …/play` | Forward `item_ids`, `start_secs`, `audio_index`, `subtitle_index` to existing play-items call including `audioStreamIndex`/`subtitleStreamIndex`. Do not silently drop requested streams or claim client compliance. |
| `POST …/playstate` | Allowlist `Pause`, `Unpause`, `PlayPause`, `Stop`, `NextTrack`, `PreviousTrack`, `Seek`, existing rewind/fast-forward. Reject idle. Skip redundant pause/resume because some TV clients toggle on either command. Compute deltas from reported position, clamp at zero and known duration, convert seconds to 10,000,000 ticks/s once. |
| `POST …/volume` | Exactly one of `level`, `step`, `mute`. Map to `SetVolume`, `VolumeUp`, `VolumeDown`, `Mute`, `Unmute`. |
| `GET …/tracks`, `POST …/tracks` | Read now-playing stream metadata and active indexes; label unknown selections. Require current item and correct stream type. Set `SetAudioStreamIndex` or `SetSubtitleStreamIndex`; `-1` disables subs. Reject unsupported or unverifiable selections. |
| `POST …/message` | Preserve header and text, apply same target guard. |

For volume/track writes require the advertised command, else 409 `unsupported`. Use `POST /Sessions/{id}/Command` with `{"Name":"SetVolume","Arguments":{"Volume":"40"}}` or `{"Name":"SetSubtitleStreamIndex","Arguments":{"Index":"-1"}}`. String values and case matter. Reply `{ok:true,dispatched:true,session:{id,user_name,device_name}}` or `dispatched:false` with no-op reason. Human text says “sent”, never “playing”. `next` operates on the TV queue, not Runefin's local queue.

## Additional verbs

### `download season <series> <season_num>`

Resolve only `Series`. `POST /series/{id}/seasons/{n}/download` selects `item_type='Episode' AND series_id=?1 AND COALESCE(season_number,1)=?2`, ordered by episode number then ID. Preserve season 0 specials; null means season 1 as in `db.rs:621` (67 observed episodes). Return 404 with available seasons if empty. Respond `{series_id,season,queued:[id],skipped:[{item_id,reason}],failed:[…]}`. Exit 1 with partial details if any enqueue failed. Queued does not mean downloaded.

Share the single-item scheduler in `runefind/src/proxy.rs:157-233`. Reserve per-item IDs atomically, skip valid completed files and active jobs, persist queued state before reporting it. Limit to two concurrent workers, not one per episode. Check cancellation/generation after acquiring a slot and before final rename; removal must not let an old worker resurrect a row. Release reservations on every path. Reconcile orphaned `downloading` rows on restart and retry missing files without invalidating healthy offline copies.

### `played <id> [--unwatched]`, `favorite <id> [--remove]`

Use existing `POST /items/{id}/played|favorite` with `{value:true|false}`; these are set operations, not toggles. Replace unconditional success in `api.rs:332-369`. Validate item, transactionally update indexed columns and `payload_json`, enqueue versioned pending intent, then publish `item.updated`. Played/unwatched on a Series or Season must cover local descendants and reconcile older pending progress. Reset resume position; do not invent a last-played time for unwatched. Favorite updates use a new pending-favorites table alongside pending progress.

Flush in `sync_all`, scope intents to server/user, serialize per item and remove only the confirmed revision. Preserve newer local intent across catalog refresh. Return `{ok,item_id,value,synced,pending}`; offline/transient failure is success only after durable queueing. Permanent rejection must surface a failed intent and nonzero exit, not endless silent retries. Unknown ID 404, DB failure no upstream mutation.

### `stats`

`GET /stats` → `{library,watch,playback}`. Library: counts by type, favorites, playable runtime, completed download count and bytes. Watch: played and in-progress counts; `watched_secs_estimate` sums runtime for played and bounded resume position for unplayed Movie/Episode/Video only. Never double-count series or multiply by play count. Report missing runtime counts. Playback: fresh active snapshot or null, optional `vo_drops`, `decoder_drops`, `avsync_secs`, `estimated_fps`, `video_bitrate_bps` from mpv `frame-drop-count`, `decoder-frame-drop-count`, `avsync`, `estimated-vf-fps`, `video-bitrate`. No historical telemetry claim.

### `screenshot [--with-subs] [--zipline]`

`POST /playback/screenshot {with_subs,upload_zipline}` uses the **same hub**, active generation and deadline. Daemon chooses unique owner-only output beneath `screenshots_dir`. App maps the request to the existing `PlayerCmd::Screenshot` (`runefin-player/src/lib.rs:52,520`), video only by default, subtitle mode on request. Connect async mpv command replies in `ffi.rs` via `reply_userdata`; check result/error before ack. Verify a nonempty regular file inside the owned directory before reporting success. Clean partial files on failure and never upload after expiry. Explicit `--zipline` only: extract the configured uploader from `export_clip`, run off the render thread, bound execution, validate its returned URL. Return `{local_path,bytes,zipline_url}`. Upload failure exits 1 with local path/bytes in `error.partial`; retain the capture. No upload on ordinary screenshots.

## Automated acceptance matrix

Add `runefin-cli/tests/cli.rs` plus shared fixtures. Use the built `CARGO_BIN_EXE_runefin`, isolated temporary HOME/XDG roots, cleared environment, no keys/proxies, explicit `RUNEFIN_DAEMON_URL`, 15 s default child timeout and kill-on-drop. Start listeners on `127.0.0.1:0`, not the live port. Use `runefind` and `axum` as dev dependencies. Build `AppState` around `Db::open_in_memory()` with a movie, series, null-season episodes, external-before-internal subtitles, queue and test directories. Update the literal in `runefind/tests/api_tests.rs:136` and explicitly disable the decider there and in new fixtures. No real provider, user bus, upload, player or Jellyfin in CI.

| Layer | Assertions |
|---|---|
| Parser and process | Traverse all command leaves against a fixture registry (69 existing leaves, plus new ones). Test both modes, flags before/after, override precedence, trailing slash, help/version, invalid/missing values, signed inputs, NaN/Inf, blank play, unsupported sort and bad URI. Invalid input sends zero requests. Assert exact exit and stream contract. |
| Recording HTTP stub | Assert method, encoded path/query and body. `seek +15` → `seek_relative`, `125` → `seek_absolute`, `rewind-line` → `sub_seek dir=-1`, `tracks sub -1` → explicit null. 404 vs 502 lookup, non-JSON 200, empty 204, timeout, closed port, DELETE context. No fallback play on 502. Sentinel secrets absent from both streams. |
| Real daemon router over TCP | Exercise all leaves with expected status and DTO keys/types, not merely non-null JSON. Check offline gates separately from 404/405/422 route drift. Verify queue add/list/remove/events, room unknown user, Seerr failure, track-cache hit/miss, combined audio+sub overrides, delayed persistence failure, stats math and favorite replay after restart. |
| Fake app on actual SSE | Fragment UTF-8, attach/reconnect, stale detach, wrong-epoch ack, duplicate/late ack, overflow, timeout, disconnect, stale paused state, same-count device swap, failed load retaining queue row, two cold requests launching once via fake launcher. Assert one recipient, no replay and pending map drains. |
| Fake Jellyfin | Stub session discovery before action. Test ID precedence, words, ambiguity, uncontrollable, idle, redundant pause, unsupported fixed volume, exact strings and track types. Seek 12.5 s → `/Sessions/s1/Playing/Seek?seekPositionTicks=125000000`. Assert zero mutation on guards. Include success fixtures for admin, SyncPlay, Seerr and isolated clip/mal adapters. |
| Worker and security failures | Concurrent single/season requests, cancellation then re-add, missing completed file, orphan restart, screenshot empty/late/error and upload failure. Foreign Origin/Host or missing credentials cannot launch, mutate or claim a player. Second daemon bind failure must leave the first socket reachable. |

Run `cargo test -p runefin-cli -p runefind` then root `./check` (format, workspace Clippy with warnings denied, workspace tests). Keep a separate opt-in desktop test: with one healthy service and the app closed, play a fixture, pause, seek backward, rewind a cue, change a device, capture locally, stop and open the same item link twice. Assert one window, one app, fresh readback, no stale activity and no duplicate execution.

## Landing order and unproven edges

1. Redaction, daemon ownership and access guards; establish process fixtures, error contract and validation. Update README examples and document `tracks decide` side effects.
2. Shared identity, deeplink and protocol types; land hub, engine replies and app attachment together. Gate launch on capability negotiation. Install matching CLI, daemon and app builds; an incompatible peer must fail explicitly, never silently fall back to broadcast.
3. Enable launch and queue confirmation. Ship live tracks/device fixes and screenshots against that protocol. Remote resolver and Jellyfin command work can proceed independently.
4. Land transactional flags, stats and the bounded download scheduler with restart fixtures. Gate release on the matrix above.

**Unproven:** live mutations were intentionally excluded. No controllable TV was available; Jellyfin 12 server behavior and installed Android TV/ZipTV versions need a foreground-device test, especially pause toggling, stream selection on play, next and fixed volume. Measure cold attach, hidden-workspace wake, killed-app detection, image subtitle seeking and HDR/10-bit DMA-BUF capture. The proposed suite has not been compiled or run. No service repair, token rotation or source change was made in Stage 1.
