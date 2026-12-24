# Division 4 · Cinema player interaction blueprint

Stage 1, source baseline `0c7f033`, Rune `080b627`. Paths below are relative to `crates/`; `app` means `runefin-app/src`, `engine` means `runefin-player/src/lib.rs`. New types and methods are proposals. No production changes are included.

## 1. Fix the subtitle click first

**A row can switch subtitles to Off and report success in the same click.** There are three independent facts behind the report:

1. `app/views/player.rs:953–1026,1099–1114` counts Jellyfin streams, including external files, to invent a one-based mpv `sid`. `app/state.rs:837–886` repeats that on load. `runefin-core/src/jellyfin.rs:63–79` streams the static container. No code attaches the sidecars. In the observed manual override the selected English SRT was Jellyfin index 2, following two other externals. The only embedded subtitle was French ASS at index 6. The click requested `sid=3` where only `sid=1` existed. Even choosing French by ordinal would be wrong.
2. In a one-subtitle mpv 0.41 reproduction, setting `sid=3` returned success and read back `no`. The engine ignores set errors and polls the actual selection (`engine:492–505,698–756`). Off lights up. Meanwhile the row mutates `active_decision`, posts a series override and emits “subtitle track saved for series” without waiting for either operation. `app/client.rs:564–584` discards the HTTP result. The toast also intercepts presses over the bottom-right controls.
3. Headless presses on the baseline kept Tracks mounted for primary, Off, 2nd and header. No evidence of a bubbling dismissal. The exact historical pointer sequence is unproven; the invalid selection and premature toast are reproducible. Audio Output, Speed and Chapters **do** explicitly close themselves.

Release gate: from that four-subtitle fixture select English, see the English cue now, switch to French, assign English as second, then switch again without reopening. The previous selection survives a failed fetch. No pause, false saved message or accidental series write. Until sidecar loading works, disable unloaded entries with a reason; never send a guessed ID.

### One input target per press

Rune sources under `~/.cargo/git/checkouts/rune-c9b805e9ed8a3730/080b627/crates/`: `rune-el/src/el/handlers/press_drag.rs:35–50` installs a handler. `rune-runtime/src/runtime/input/hit/query.rs:415–441,646` finds the topmost eligible target; `action/dispatch.rs:259–269` invokes that target. No DOM-style stop propagation call is needed.

Keep `view_fullscreen` (`player.rs:66–127`) as siblings, back to front:

```
native surface  ->  passive stats, cue, skip / Up Next  ->  HUD  ->  popover shell + controls
```

- Keep the surface as the outside target: `touch_hud(); if popover != None { close(); return; } else { TogglePause }`. No pause handler on the root. Keep the keyed `popover_shell` background `.on_press(|app: &mut App| app.touch_hud())` for padding/header hits. Primary and 2nd are sibling targets. Close only on ×, Escape, same trigger or outside press. Another trigger replaces the panel in one click.
- For strict outside dismissal over **other interactive** controls, insert a transparent full-player press target **above** those controls and **below** the shell while open. Keep the keyed trigger cluster above that target, mounted once. Its only action is `touch_hud(); close();` with no redispatch. Block drag starts below it too (gate timeline/volume handlers while open). The baseline surface already handles bare video; no second handler on the shell's parent. Suppress hidden Up Next actions. Keep the application modal/palette layer above the player.
- Remove explicit resets at `player.rs:1361,1434,1561`. Keep all four sheets open on choice. Render an outlined pending check immediately, a solid selected check only from matching readback, or the previous check and an inline error on rejection. Stable row keys preserve scrolling and focus. Never toast routine selections. Route unrelated `ToastOverlay` (`app/main.rs:636`) above the measured HUD, clear of occupied panels/card; queue nonessential notifications when no rectangle fits.

### Live selection contract

| Boundary | Authority and proposed data |
|---|---|
| App → engine | `LoadId(u64)` per play attempt, including replays. `SelectionIntent { load, seq, slot, target }`; slot = audio, primary or secondary; target = `Off`, `Live(kind,id)` or `Attach(source,index)`. Never treat an mpv ID as a catalogue index. |
| Engine → app | Immutable `TrackSnapshot { load, revision, tracks, aid, sid, secondary_sid, visible, secondary_visible, delay }`; `SelectionResult { load, seq, actual, error }`. A live key includes load, kind and ID. The engine owns mpv access; the view never calls it. |
| Catalogue → player | `TrackMap` links a live key to at most one `(item, source, Jellyfin index)`. Keep external filenames/URLs local. Unmapped tracks remain playable but cannot be remembered or reported by guessed index. |
| App → daemon | Explicit **remember for episode** or **remember for series** posts the complete confirmed tuple of Jellyfin indexes, including explicit Off, scope and stream signature. A selection alone changes playback. No remote round trip before applying a live choice. |

Implementation order:

1. Replace `pending_tracks` (`engine:445–451,564–585`) with a load-bound plan. Invalidate pending work on load/stop; clear stale duration, track list, selection, cues and marks. Associate `FILE_LOADED` with the actual load (unique nonsecret load query on the local stream URL plus `path` check, or a verified playlist-entry ID), not just the latest request. Don't publish ready until matched. Reset `aid=auto`, both subtitle slots to `no`, visibility and both delays even when zero. Then resolve the saved primary **and** secondary against this file. Never apply a late default over a manual command.
2. Read mpv `track-list` after load, track changes, attach and selection, with the existing 120 ms poll as reconciliation. Parse structured data using the existing string/JSON pattern (`engine:764,828`) with fixtures for the deployed mpv; use typed node/indexed properties if parsing fails. Distinguish unavailable from an empty list. Capture `type,id,ff-index,lang,title,codec,external,selected,main-selection,forced,hearing-impaired`, channels and video metadata. `main-selection=0/1` distinguishes the subtitle slots; check `aid/sid/secondary-sid` and visibility too. Hidden is not Off. Publish on change, outside the 500 ms daemon state broadcast.
3. For the same direct-play source, verify `ff-index` against kind and embedded stream metadata. If absent, allow an embedded-only ordinal **mapping** only for verified matching counts, order and descriptors; ambiguity means unmapped. Never derive a command ID by ordinal. Map sidecars by the exact attachment registered for that load. `app/state.rs:988` must translate progress back to Jellyfin indexes. Keep CLI/remote command namespaces explicit (`runefin-cli/src/main.rs:698–729`); translate at the boundary, not twice.
4. In `runefind/src/api.rs` add a local `GET /proxy/subtitle/{item}/{source}/{index}`. Resolve the actual media source and validate the stream is an external subtitle of that source. Use a trusted Jellyfin delivery path or construct the server's `/Videos/{item}/{source}/Subtitles/{index}/Stream.{ext}` with server-side auth and codec-appropriate extension. Verify this route against the installed server before shipping: `delivery_url` can be null and the item ID need not be the source ID. No arbitrary URL/path proxy or tokens in logs/UI. Bound timeout/size, reject bad status or invalid content, preserve ASS formatting; unavailable offline sidecars get a disabled reason/retry.
5. Show live rows first; unmatched sidecars are separate **loadable** rows, never prechecked. After ready, attach a saved or clicked sidecar once per source/index with asynchronous `sub-add <local-url> auto <title> <lang>` and a correlated reply. Register pending work before dispatch. Match the resulting external track in the refreshed list, **not** the command return value or last row. Keep the old selection while loading. Check for automatic changes, restore the latest desired tuple if necessary. Cancel obsolete work on replacement; discard stale replies and detach any positively identified stale addition. Deduplicate rapid requests.
6. Serialize tuple changes on the engine thread. Validate IDs against the current list; disable 2nd on primary. Promoting the second clears it first (mpv can accept a collision and change nothing). Clear a conflicting secondary, set primary and visibility, then set a distinct secondary and its visibility. Off clears both; toggling 2nd off clears only secondary. Check each result, refresh immediately and verify the entire tuple. On failure/timeout restore the prior valid tuple if still current, reread and show actual state plus retry. Coalesce rapid clicks to the latest desired tuple; old acknowledgements cannot commit or revert newer intent. Acknowledgement must belong to the current load and sequence.
7. Replace duplicated dispatch in `app/overlays.rs:389–578`, palette `app/commands.rs:186–187`, popover, keys and remote actions with the same controller. Route active playback palette actions to player panels; reuse the controller for Settings audio output. `SaveTrackOverride` must return a correlated success/error after checking status and response. Handle DB lock failure as error (`runefind/src/api.rs:572–577`). Persist only fully mapped tuples, never turn “unmapped” into Off. On save failure leave playback alone and offer retry. Preserve item-over-series precedence (`db.rs:778–828`). Validate even user overrides against `stream_signature` (`api.rs:518–532`); on mismatch rematch a unique semantic track or ask, never replay an unrelated index. Protect manual saves from in-flight automatic decisions.

## 2. Shared layout and glass controls

Create one `PlayerLayout` from the root's logical bounds (`app/main.rs:641–644`), measured HUD height and occupied rectangles. `760×520` is the supported minimum. Video always fills the root with `SurfaceFit::Fit`; UI uses window coordinates, not the letterboxed image. Reserve 28 pt side gutters, a full-width timeline and a transport row. Below measured fit, collapse volume to a button opening a slider, then move secondary tools to a second row or overflow. Never shrink the rail to accommodate labels. Compute `overlay_bottom = hud_visible ? measured_hud_height + 12 : 32`. Replace fixed 118/126/130 offsets together. Cap sheets to available height with a scrolling body and fixed header. Keep the active row in view on open only.

Use `theme.rs:238` glass with 12 pt radius, 1 pt hairline, charcoal tint and 20–28 pt backdrop blur. Start near 70% opacity, increase for bright frames or use an opaque fallback without blur. Use ivory labels, mono times, amber selected check plus accessible selected state. Minimum 34 pt rows, truncated titles with full accessible labels, distinct keyboard focus. Respect reduced motion. Pin the HUD during menu, focus, drag and pending interaction; restart its idle timer on release. Stats and Up Next mount **before** the early HUD return, independently of auto-hide.

| Panel | Interaction |
|---|---|
| Tracks `U` | Audio, subtitles Off, primary row and sibling `2nd` toggle. Label language, actual title, codec, forced/SDH and external status. Distinguish duplicate titles. Footer `−0.1s [Z]`, `0s`, `+0.1s [X]`. Engine serializes integer-tenth nudges against the latest desired delay, applies both subtitle delays, reads back, then debounces item save. Five rapid X presses add 0.5 s, not 0.1. |
| Audio Output `O` | System auto, PipeWire and other devices by stable name. Compare full lists including empty and same-count replacements (`state.rs:946`); refresh on hotplug. Confirm `audio-device` before saving policy; show disconnected device/fallback honestly. |
| Speed | Retain presets, add ±0.05 and 1× reset, clamp 0.25–4×. Show actual speed and persist confirmed value under existing cinema/YouTube key. |
| Chapters `C` | Prefer valid mpv `chapter-list`, else catalogue chapters. Share sorted starts with hover. Seek through the timeline controller, check the active interval, keep sheet open. |

### Stats for Nerds `I`

Independent top-left glass region below the title, fixed mono columns, no scrim. Toggle `stats_open` and engine `SetStatsEnabled`; sample extra diagnostics at 2 Hz only while shown. Keep local, reset on load, show `n/a` when unavailable. Do not claim hardware features from configuration alone.

| Line | Measured source |
|---|---|
| Video / size | Selected video codec, profile, FPS, decoded pixel format and bit depth; source dimensions → actual render target. Remove `ABGR2101010` ⇒ 10-bit source inference (`player.rs:1867`). |
| Range | `video-params` transfer, primaries, available luminance; PQ/HLG, HDR10 metadata, DV profile/level and known base layer. Separate source signalling from actual display output. |
| Bitrate | `video-bitrate`, `audio-bitrate` in Mb/s; catalogue `bit_rate` only as labelled average. |
| Decoder / output | `hwdec-current` (label `vaapi-copy` as copy-back), actual render node, backend, DMA-BUF fourcc, modifier in hex and fence mode from allocation/import. Software fallback has no fabricated modifier. |
| GPU / drops | `gpu_pass_us` is Rune's pass (`engine:85–93`), in µs. Show mpv fresh `vo-passes` separately only with valid timings and converted units. Report `frame-drop-count`, `decoder-frame-drop-count`, pool starvation, render and push failures separately. |
| Buffer | `demuxer-cache-duration` in seconds ahead, cache bytes and input rate where available; distinguish zero from unknown. |

## 3. Timeline, volume and line rewind

`player.rs:409–655` already has drag preview, bands and clip marks. Extend it rather than installing another recognizer.

- One keyed hit rail, at least 28 pt tall, with a thin centered painted bar. For finite positive duration `D` and width `w`, `f = clamp(local_x/w, 0, 1)`, `t = f*D`. Otherwise disable seeking and omit fractional children. Rune `rune-el/src/el/layout/pointer.rs:227,266`: `on_pointer_move_local` stores `timeline_hover` as a fraction; `on_hover_change(false)` clears hover only. Resolve the last chapter starting at or before `t`. Anchor a bounded timecode + truncated name pill to a 1 pt marker at `left_frac(f)` via `anchored(marker, Side::Top, Align::Center, 4.0)`, `anchored_flip(false)`, `anchored_margin(28.0)`. Remove `ml(-96)` and fractional guesses.
- `on_drag` Down/Move previews a clamped target without pausing or seeking on each pixel. Up commits exactly one `SeekAbsolute` even for a click; `cancelled()` on Up means discard (`handlers/press_drag.rs:223`). Escape, capture loss and load change cancel. Draw position = drag → pending seek → engine; hover never changes progress. Hold pending until matching seek/restart and fresh position, or 1.5 s timeout then reconcile. Block auto-skip and advance during drag/seek. A deliberate seek into a segment suppresses automatic skipping until exit; manual Skip stays available.
- Paint in order: base, played fill, segment bands, outlined translucent clip range, chapter ticks, in/out marks and playhead. Clip finite intervals to `[0,D]`, discard empty/reversed intervals; use separate thin lanes for overlaps. Slate intro/recap, violet outro/preview, green sponsor, teal self-promo/interaction; include category text in hover. `runefind/src/api.rs:389` currently gates SponsorBlock fetching. Respect opt-out; separate display from auto-skip if exposing independent preferences.
- `[` sets in and clears old out. `]` requires a later time, sets out and invokes existing export once. Share preserves an existing out (`player.rs:350`), otherwise uses current position. Block duplicate export while pending. Clear marks, hover and pending on stop/load before `state.rs:943–944` copies marks over snapshots.
- Use `rune_kit::headless::Slider::new_f64` with keyboard, focus and Escape restore. Volume range 0 to actual `volume-max` (tested 130, current engine clamp 150), notch 100. `M` and button send explicit `SetMuted(bool)` from latest desired state. Up/Down ±5 and slider changes unmute. Hold the local value through drag and until readback or 800 ms; coalesce moves, always deliver final value. Escape restores pre-drag volume and mute. Preserve keys in compact mode.
- `A` starts `SubSeekCue { load, seq, origin }`. Don't copy pre-seek `active_sub_text` (`state.rs:1034`). Observe `SEEK` then `PLAYBACK_RESTART`, verify movement and read fresh subtitle text. Ignore unrelated seeks and superseded requests. No movement after 600 ms: “no earlier line”; movement without text: “previous line”. Show a two-line translucent banner centered above controls, away from Skip/card. Use `tx.animated()` unless reduced motion, `tx.wake_after` for expiry even paused; replace on repeat, never stack.

## 4. Up Next

Carry a verified successor through `app/client.rs:439–555` in `ReadyToPlay { request_id, item, next_episode, … }`. Use the **playing** episode's position in series play order, not a resume suggestion. Skip duplicate episode codes and self; don't cross from specials into season one. No valid successor means no card. Send ready before asynchronous prewarm. Match `PlayFailed` and ready replies by request ID, invalidate on Stop or newer intent. Queue Next remains a separate labelled action.

Use `UpNext { load, current_id, next, phase: Armed | Dismissed | Loading(request_id) | Failed }`. Only evaluate current, ready episodes of known duration >30 s. While armed:

```
start = min(duration - 15, earliest valid Outro start in second half, if any)
visible = position >= start
seconds = ceil(max(0, duration - position) / clamp(speed, 0.25, 4))
```

Render a 320×304 pt glass card 28 pt from right at `overlay_bottom`, with 320×180 reserved still via `card_art_spec` / `get_artwork` and `SurfaceFit::Fill`. Fall back to a dark placeholder; compact to a smaller 16:9 still beside metadata when height is tight. Series · S01E02 (or confidently parsed E02), cleaned two-line title preserving intentional dots, “playing in 10s”, **Play Now [Enter]** and **Cancel [Esc]**. Keep body presses inert. Freeze during pause/buffering, recompute after seek/speed changes. Hide behind a panel, never layer active buttons underneath it.

- Count to actual EOF, not Outro end; preserve post-credit scenes. Respect explicit auto-skip only to the segment end. Card dismissal suppresses auto-advance for this load even after seeking away and back. Seeking before start hides an armed card.
- With `keep-open=yes`, publish `media_ready` and `eof_reached` (serde defaults for old snapshots). Only advance on matching real EOF near duration, no error/stop, armed and no scrub, pending seek, menu, dialog or palette. A rounded zero or pause alone never advances. Gate on autoplay policy and confirmed local playback authority; coordinated sessions require leader authority, not a guessed absent group ID. Hold and re-evaluate after blockers clear.
- Enter or EOF atomically transitions Armed → Loading before dispatch. One request only, preserve PiP if docked. Failed shows Retry, no loop. Cancel invalidates pending request if still cancellable. Serialize final stopped progress behind prior updates for that load and drop subsequent stale ticks. Report actual position. For Play Now from an Outro before the daemon's 92% cutoff (`api.rs:679`), use explicit completion intent on accepted handoff rather than inventing a position. No completion on failed handoff.

## 5. Corner PiP and keyboard ownership

Replace `main.rs:597–602` fixed offsets with `PipState { corner, width, gesture, hovered }` and a pure bounds function in `app/pip.rs`. Mount the same native surface exactly once outside `Route::Player`; retain playback across routes. Start 328 pt wide, 16:9 viewport, `Fit` video, no separate footer. Inset from safe bounds above the app footer by 16 pt. Clamp width to 240–640 and available width/height, relaxing the minimum when necessary.

Drag the body from its original rectangle plus total pointer delta, clamp continuously. Below movement slop a click expands; above slop suppress the click. On release snap to nearest safe corner using bounded velocity projection; Escape/cancel restores origin. Resize from the inner corner, keeping docked corner fixed and aspect locked. Re-clamp on window change. Follow pointer without easing, animate snap only. Scale the surface in layout; do not rebuild DMA-BUF pools per move. Use `hover_group` / `group_opacity` for play/pause, mute, expand and stop, also exposed on focus or pause. Give controls and resize grip independent hit targets; hidden controls must not intercept clicks.

Centralize `app/main.rs:on_key` and update `app/overlays.rs:638` shortcuts. Preserve palette/modal, typing and active chord precedence. In Player, Escape cancels gesture → closes sheet → cancels visible Up Next → hides stats → existing blur/back/PiP, consuming one step. Enter respects a focused action (especially Cancel) before Play Now. Don't trigger transport from focused sliders or repeat destructive actions. PiP never takes browser-route keys; if autoplay is enabled and authorized it can advance in place without showing the fullscreen card.

## 6. Integration and release evidence

Land in order: load identity and snapshot contracts → live mapping, sidecars and verified selection → shared layout/input and sheets → timeline, volume, cue and PiP → countdown and diagnostics. Merge `App::poll`, `on_key`, `view_fullscreen` and the engine event drain once. Do not stack independent scratch patches: they touch the same handlers. Keep `./check` (fmt, workspace clippy with warnings denied, workspace tests) as the build gate.

| Test boundary | Required evidence |
|---|---|
| Real libmpv + local subtitle proxy | External-first fixture above, embedded-only, unknown mapping, delayed/404 sidecar, duplicate language, secondary promotion, bad ID returning success, hidden subtitles, rapid A→B and next-file load before A finishes. Assert visible cue and both actual slots, no wrong write, no carry-over, no auth leakage. Test save failure separately from playback. |
| Rune hit testing | Dispatch real down/up on every row, 2nd, header, padding, ×, outside video, underlying HUD and another trigger with toast present. Assert one action, unchanged pause state on dismissal, stable focus, correct check; next bare video click pauses once. Run also via palette and keyboard. |
| Geometry | Headless layouts at 760×520, 900×600, 1360×860, 1920×1080, portrait, ultrawide and 2× scale. Assert no overlap/clipping, edge tooltip inside viewport, no marker drift, no invisible interceptors; inspect bright and dark video frames. |
| Time and failure | Fake clock for drag cancel, seek timeout, skip suppression, clip 10–20 shared at 500, five rapid delay/volume steps, repeat rewind while paused, stale EOF/load, missing still, post-credits, 2× pause/buffer, Enter+EOF, Esc, retry, Stop, PiP and nonleader. Assert one transition and final progress ordering. |
| Native playback | Watch a real episode transition and verify loaded still; inspect 8-bit SDR in a 10-bit buffer, HDR10/DV, software fallback, audio hotplug, 4K PiP drag and disabled-stats overhead. Compare values with live mpv and renderer counters. |

Evidence boundary: specialists reproduced the bad-ID and pointer behavior separately and exercised isolated prototypes. Integrated playback, authenticated sidecar delivery, live display contrast, GPU behavior and coordinated-room authority remain unproven. Passing isolated tests is not a release sign-off.
