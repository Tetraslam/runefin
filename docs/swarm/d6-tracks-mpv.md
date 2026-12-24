# D6 | Resume the right track and prove the switch

Stage 1, baseline `0c7f033`. Design and read-only findings, not an implemented fix. Paths below start in `crates/`. All five audits returned. Evidence is from tetrapod (Jellyfin 12.0.0), the local catalog, mpv 0.41.0 probes and code inspection. No provider call or server preference write was needed.

## Reproduced failure

Nichijou S1E2 had a stored `user_override` of **audio 4 / sub 2** and a player snapshot with **no subtitle**. This is a concrete reproducer for the report, not proof of which episode the user clicked.

| Jellyfin index | Catalog | Static file in mpv | After adding sidecars in 0,1,2 order, observed |
|---|---|---|---|
| 0 | English ASS external | absent | sid 2 |
| 1 | English SRT, hearing impaired, external | absent | sid 3 |
| 2 | English SRT external, saved preference | absent | sid 4 |
| 3 | Video | ff-index 0 | unchanged |
| 4,5 | Audio | ff-index 1,2 | unchanged |
| 6 | French ASS embedded | ff-index 3, sid 1 | sid 1 |

`runefin-app/src/state.rs:837-894` counts entries of each kind in Jellyfin order, adds one, and sends guessed IDs before mpv opens the file. `runefin-player/src/lib.rs:445-451,564-582` loads only video, never `sub-add`. Thus #0 selects French and #2 requests nonexistent sid 3. Loading sidecars without changing the mapping would still be wrong. The IDs in this table are observations, never constants.

Both `views/player.rs:863-946,1003-1115,1148-1175` and `overlays.rs:376-520` repeat the guess. The primary click is **not** an intentional toggle. They send unchecked commands, save whole series decisions and announce success immediately, even without a player. `client.rs:564-586` discards the HTTP result. The popover edits `active_decision` optimistically; the dialog can submit stale sibling values. An invalid selection, a missing sidecar or a stale snapshot can look like Off. There is no trace proving a specific pointer dismissal. Test event routing too.

Other ways to lose the user's choice:

* `runefind/src/api.rs:504-578` trusts any manual row despite layout drift; a cache miss writes inferred choices to the same scope. `db.rs:778-855` returns one row, not per-slot preferences, and upsert leaves the original item ID stale. 22 of 36 sampled series have mixed layouts. Mr. Robot #0 can be an external subtitle or video.
* `client.rs:424-563` fabricates `None` on decision failure, which becomes subtitles off. `state.rs:886` discards secondary. The engine doesn't always reset secondary or zero delay. Concurrent bridge tasks (`client.rs:227-236`) can finish out of order.
* `runefin-cli/src/main.rs:698-725` uses a single number for live mpv ID and saved Jellyfin index. `state.rs:979-990,1170-1182` sends live IDs back as Jellyfin indexes. `api.rs:656-661` acknowledges dispatch, not application.

## Contract and ownership

The unit of work is one selection for `(app_epoch, load_id, item_id, media_source_id, slot, revision)`; a dual-sub swap, if supported, is one verified pair. The app allocates `load_id` **before** `DecideTracksAndPlay`, including remote play. Each new play/stop invalidates earlier preparation responses. The engine alone mutates mpv and confirms actual playback. The daemon owns authenticated sources, durable preferences and catalog-to-source metadata. UI and CLI express intent. Never use a predicted decision as observed state.

Account scope is `(server_id,user_id)`. A playlist entry is the lifecycle boundary inside the engine. A sidecar belongs to one immutable source revision. Exercise the large cases: 532 external subtitles across 410 of 1,053 catalog items (155 without embedded subs), 140 items with duplicate fingerprints and multiple sidecars per file. The heuristic replay below uses a different, non-YouTube population.

### Shared types (`runefin-core/src/models.rs`, new `tracks.rs`)

```rust
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MpvTrack {
    pub id: i32,
    #[serde(rename = "type")]
    pub kind: String, // audio | sub | video
    pub lang: Option<String>,
    pub title: Option<String>,
    pub codec: Option<String>,
    #[serde(default)] pub external: bool,
    #[serde(default)] pub selected: bool,
    #[serde(default)] pub default: bool,
    #[serde(default)] pub forced: bool,
    #[serde(alias = "ff-index")] pub ff_index: Option<i32>,
    #[serde(alias = "demux-channel-count")] pub demux_channel_count: Option<i32>,
    #[serde(alias = "main-selection")] pub main_selection: Option<i32>,
    #[serde(default, alias = "hearing-impaired")] pub hearing_impaired: bool,
    #[serde(default)] pub jellyfin_index: Option<i32>, // assigned by resolver only
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TrackChoice { Auto, Off, Track { key: TrackKey } }
```

`TrackKey` fields: `source_item_id, media_source_id, stream_signature, stream_type, codec, role: String`, `jf_index: i32`, `ff_index, channels: Option<i32>`, `lang, title: Option<String>`, `external, forced, sdh: bool`. Keep original title, not localized display text, and distinguish full/signs/foreign-only/commentary/descriptive/dub roles. `Auto` means unresolved/no preference, `Off` is a positive subtitle choice. In the choice plan each slot carries `choice`, `origin`, `reason`; transport/parse failure yields unresolved, never Off.

Add `#[serde(default)]` to each new `PlaybackSnapshot` field: `tracks: Vec<MpvTrack>`, `load_id, state_seq: u64`, `media_source_id: Option<String>`, `loading, tracks_ready: bool`, `ended: Option<PlaybackEnd>`, `external_status: Vec<ExternalStatus>`, `jf_audio_index, jf_subtitle_index, jf_secondary_subtitle_index: Option<i32>`. Preserve legacy `audio_index/subtitle_index/secondary_subtitle_index` as **mpv IDs**. Missing index during loading is unknown. Represent confirmed Off explicitly in the selection result. Do not expose `external-filename`, raw URLs or credentials. CLI can project `id/type/demux_channel_count` to D11 `mpv_id/kind/channels`. Bind by `(kind,id)`, never ID alone.

### Load and refresh (`runefin-player/src/{ffi,lib}.rs`)

1. Replace guessed `*_mpv_id` on `LoadRequest` with source streams, sidecar descriptors and a three-slot plan. On replace/stop cancel pending commands where possible, retire old generation and atomically clear tracks, IDs, map, readiness, pending selection, cue text and terminal state. Mark opening, don't poll the old file into the new snapshot. Check `loadfile … replace` result. Capture `playlist_entry_id` from command result, or immediately read `playlist/0/id` for the single-entry replace contract. Fail closed if unknown. Don't issue early `pause=no`.
2. Mirror installed `mpv/client.h` C ABI. Add `START_FILE=6` (`i64 playlist_entry_id`), `COMMAND_REPLY=5`, `PROPERTY_CHANGE=22`, `QUEUE_OVERFLOW=24`, `mpv_observe_property`, `mpv_command_async`; bind end-file as described below. Copy event data before the next wait. Observe `track-list`, `aid`, `sid`, `secondary-sid` with distinct userdata and `MPV_FORMAT_NONE=0` after initialize. Mark dirty and coalesce reads after draining. `START_FILE` records actual entry. Only consume pending plan on `FILE_LOADED` **if started == expected and both present**. A stale A `FILE_LOADED` arrived after B's load command in probes. Changes also arrive before load with all selections false.
3. Read `track-list` outside the snapshot lock. Parse raw JSON with `serde_json::from_str::<Vec<MpvTrack>>` if the raw string is JSON; use a private flattened wrapper for `external-filename`. **Do not depend on string formatting**: support native `mpv_get_property(..., MPV_FORMAT_NODE=6, ...)`, array 7 of maps 8, converting string/flag/int64 fields to the same DTO, with one owning guard calling `mpv_free_node_contents` on success. Never parse OSD text. Reject bad IDs, duplicate `(kind,id)` and malformed lists; ignore unknown keys. `[]` is valid, unavailable is not. Retry dirty reads, use bounded periodic reconciliation if observation fails. On event overflow revalidate playing entry and loaded state; if unprovable mark unavailable and require reload rather than consuming another entry's plan.
4. Bind tracks, apply desired audio, primary and secondary, always set `sub-delay` including zero, apply current pause intent after load. Explicit Off writes `no`; Auto uses file defaults (`auto`, secondary `no`), not the previous file's settings. If opening with a requested sidecar, suppress wrong auto-selected language until it binds. Handle add replies below. A newer user revision beats any startup plan. Never rerun startup selection on every track update.
5. Re-read after changes, including automatic fallback. Confirm via selected rows and `main-selection` (0 primary, 1 secondary) or matching `aid/sid/secondary-sid`; both subs can be `selected=true`. Retry inconsistent reads, don't report transient Off. Publish the list, actual IDs and reverse-mapped indexes in one lock with a sequence increment. Gate `poll_mpv_state:734-757` so it cannot independently overwrite them. On stop clear even if mpv still returns the old list.

### Identity resolver, no ordinal fallback

* Bind the catalog and proxy to the **same direct-play media source**. For embedded rows require compatible kind, nonexternal, normalized codec/language and no conflicting identifying attributes. Try a verified ff-index transform for the entire source, not a different offset per track. On the seven resume files tetrapod prepended externals and renumbered everything: `expected_ff = jf_index - external_prefix_len` (Nichijou 4 → 1, 6 → 3). Validate contiguous prefix and alignment against video and all available embedded metadata. Also support preserved raw ff-index for other sources. Jellyfin may drop streams; mpv's MKV demuxer doesn't guarantee ff-index. Reject conflicting transforms. Never use `ord + 1`, even when counts match.
* If alignment is unproven, require a unique, one-to-one compatible match by type, external flag, normalized language/codec, raw title, role, flags and channels. Unknown fields are not positive evidence. Reject ties and collisions. For external rows require the exact registered loopback `external-filename` and expected generation, never ff-index. Keep forward and inverse maps. A real unbound mpv row is playable by exact live ID but cannot be saved/reported as a guessed Jellyfin index.
* Same-source preferences may use an exact index only with matching signature and identity. Across episodes rematch by kind, language and role, ranking exact title, SDH, external status, codec and channels. Accept only one best candidate. Never substitute signs for dialogue, French for English or commentary for main. On missing/ambiguous manual selection preserve the stored preference, expose unavailable and keep the current valid track; don't overwrite it with inference.

## Sidecar delivery

`DeliveryUrl` was null in inspected item and GET PlaybackInfo responses (Nichijou, Kung Fu Hustle). It can contain credentials elsewhere. Don't persist, forward or log it. Probed sources had `source_id == item_id`; don't assume this. Retain `MediaSources[].Id` and its own `MediaStreams` through `runefin-core/src/jellyfin.rs` parsing, sync, stream proxy and playback preparation.

1. `runefind/src/{api,proxy}.rs`: register `GET /proxy/sub/{item}/{source}/{revision}/{index}.{ext}` (parse the final component as a single `{file}`). Validate account, source revision, nonnegative index, `Subtitle && IsExternal`, exact extension allowlist: `ass|ssa → ass`, `subrip|srt → srt`, `webvtt|vtt → vtt`. Reject paths, foreign sources, unknowns and embedded rows before fetching. Build upstream `/Videos/{item}/{source}/Subtitles/{index}/0/Stream.{ext}` from encoded identifiers with daemon auth header; the zero-tick and no-tick routes returned 200 on real samples. No arbitrary input URL, cross-origin credential redirects or upstream error bodies. Bound to 15 s and 16 MiB streamed, reject non-success, empty or HTML responses. Return complete bytes, correct type/length and `nosniff`. Use loopback-only access consistent with daemon auth.
2. Lookup pinned offline manifest → revision-matched cache → authenticated fetch. Coalesce concurrent fetches; key by account, item, source version, index and stream fingerprint. Invalidate on catalog changes and revalidate when freshness is unknown. Stage to a private temp file, atomically rename and commit manifest only after validation. Prewarm selected sidecars before video early returns. `run_download_task` materializes all supported sidecars in `offline/{safe_id}.subs/`, pins their source metadata and records missing entries before completion. Show partial availability and retry failed subs, never delete playable video. Backfill old downloads when online. `delete_download` cancels writers and removes the manifest and sidecars. Offline must work with no live catalog/network and no accidental refresh.
3. At matching `FILE_LOADED` queue wanted sidecars first with `mpv_command_async(["sub-add", loopback_url, "auto[+hearing-impaired][+forced]", title, lang])` where brackets mean append applicable flags only. Deduplicate by `(load_id, source, revision, jf_index)` in pending and bound sets; `auto` duplicates URLs on repeated calls. Serialize adds per file; don't block the render loop. Resolve userdata to the original operation, check reply error and re-read list, allowing property notification before or after reply. Only set `sid`/`secondary-sid` if **still wanted**. Reconcile `auto` side effects against latest confirmed intent. On replacement abort obsolete operations and quarantine/remove any late old-source addition only after exact filename verification. Never let late replies select on a different file.
4. During a manual switch retain the prior good selection until the requested row is ready. Failed add, timeout or failed set restores the prior selection if still current and verifies it; report actual state if rollback fails. On initial unavailable external show unavailable with retry, not a successful Off choice. Probe: 404 failed only the add, repeated `auto` duplicated rows, ASS primary and SRT secondary displayed together. All 532 sampled sidecars were SRT/ASS; VTT and the new async proxy path require integration tests.

## Preference resolution and the click transaction

**Jellyfin evidence:** seven resume defaults were consistent with automatic defaults. `DefaultAudioIndexSource` was null, user data did not expose track indexes, no session had a `NowPlayingItem`. Remember audio was false, remember subtitles true, subtitle mode Default, play default audio true, no language preference. These flags are not saved choices. The API-key Runefin session showed a zero user ID. Do not promise per-user persistence from that session. Use user-authenticated playback reporting and verify user, media source and play session before trusting server history; preserve local evidence regardless. No live last-used selection could be proven in this sample.

Resolve **each slot** in `runefind` before invoking `decider.rs`:

1. Current explicit request, then current confirmed manual intent for this exact load.
2. Valid item override, then series override rematched to the episode.
3. Verified active same-user/item/source handoff (`Sessions` play-state indexes, not another viewer or an unrelated device); then confirmed last-used item, then series, newest reliable evidence within scope. Accept server history only with explicit remembered provenance, including `-1` Off. Do not treat an arbitrary auto-selected live track as manual. Surface conflicts and provenance.
4. If no preference exists, use compatible user-configured language/subtitle policy, exact versioned inference cache, then deterministic ranking with optional model tie-break. Ordinary `DefaultAudioStreamIndex`/`DefaultSubtitleStreamIndex` are weak tie-breaks only. Resolve subtitles against the **chosen** audio. Never send resolved slots to the model for replacement. A failed lookup is not evidence of no preference.

In `db.rs` add `track_choices(server_id,user_id,scope_key,slot,origin,source_item_id,media_source_id,signature,choice_json,revision,updated_at)` keyed on the first five columns. Keep `manual`, `last_used`, `inferred` independent. Cache inference by item/source, effective audio, policy/model version and signature including raw title, index, original language, codec, channels, role, external/default/forced/HI flags. Update provenance on every upsert. Return requested item ID, not the old episode, in both `/tracks/{id}/decide` and `item_detail` (`db.rs:655`). Never hold DB lock across network work. Recheck revisions after inference; a late response can't replace a user's action.

Migrate transactionally, retaining old rows for rollback. Validate old manual source item and legacy signature before upgrading non-null choices; ambiguous legacy nulls cannot prove Off. Preserve unresolved rows for review, don't silently promote them or delete intent. Explicitly verify Nichijou #2 survives. Invalidate old inference only. Expose provenance and a reset-to-Auto operation.

* Both pickers and remote setters call one `App::request_track(slot,target,scope)` reducer. Render live rows keyed by load/kind/ID plus distinct pending/unavailable sidecars; use real active dots and a loading state. Clicking selected primary is idempotent. Only Off disables primary; make secondary removal explicit. Reject same-track dual assignment before mutating either. Keep the picker open, prevent click-through to HUD dismiss/pause, keep focus and scroll. Test both the `U` popover and dialog.
* Increment slot revision; show pending, not a speculative dot or success toast. Check property-set return and bounded matching readback. On success emit `TrackApplied {load_id,revision,slot,actual_mpv_id,actual_jf_index,off}`. Only then update UI intent and persist that slot. Save local last-used for confirmed manual actions; honor explicit item/series scope, keep session-only CLI actions ephemeral. Serialize writes per account/scope/slot with durable compare-and-set revisions and idempotent request IDs. A later click wins even when network replies reverse. A save completing after navigation may not change the new load's UI.
* `POST /tracks/{id}/override`: absent field preserves, explicit subtitle null means Off, number selects, separate reset removes preference. Decode presence explicitly, not bare `Option<i32>`. Validate source, signature, slot, type and conflicts (409 stale, 422 invalid); transactionally merge touched fields only, surface lock/DB failure. `client.rs` checks response status and parsed acknowledged revision. On success the active dot suffices. On failed switch: “Couldn't switch subtitles. Still using English ASS.” On save failure: “English SRT is playing, but wasn't saved.” Never say saved on dispatch.
* Follow D11's acknowledged command envelope. `tracks list` reads fresh `/playback`; `tracks audio|sub|secondary-sub N` uses live mpv IDs; `play --audio/--sub` uses Jellyfin indexes; only `-1`/Off disables subtitles. Reject wrong `--item-id`, stale generation or unmapped save before mutation. Remove direct CLI override POST. `/playback/state` pushes immediately on track change and active→inactive, plus heartbeat; daemon rejects old epoch/sequence. Progress uses confirmed reverse mapping only, `-1` for confirmed subtitle Off, omit unknown. Flush last valid mapped progress before stopped reporting; do not use guessed `active_decision`.

## Library replay and inference policy

Read-only replay of current **heuristic**, not a trace of paid model output. Of 1,025 non-YouTube movies/episodes with streams, 134 predicted subtitle mismatches under the current ordinal logic (83 wrong embedded, 51 missing). Targets below are recommended default policy, not claims about personal preferences. `X` = external, numbers are Jellyfin indexes. First seven are Continue Watching, last four Next Up.

| Item | Current heuristic audio / sub | Current effect → target without stronger intent |
|---|---|---|
| Kung Fu Hustle | 3 English / Off | Dub → 2 Chinese original / 4 English SRT. If #0 ASS chosen, actually load it. |
| Nichijou S1E2 | 4 Japanese / 0 ASS X | French → 0 X on fresh inference; **restore saved 2 X here**. |
| Linda Linda Linda | 1 Japanese / 3 English SRT | Keep. |
| Mr. Robot S1E1 | 2 und / 0 SRT X | Embedded #3 und → 2 / Off; honor explicit #0 X. |
| How to Train Your Dragon 2 | 2 English / Off | Keep. |
| Lovely Runner S1E1 | 2 Korean / Off | Keep; only French subs, indicate no English translation. |
| The Dangers in My Heart S1E1 | 1 Japanese / 3 ASS | Keep; avoid commentary. |
| House S1E4 | 1 English / Off | Keep. |
| Bunny Girl Senpai S1E2 | 1 Japanese / 2 ASS | Keep. |
| Grand Blue Dreaming S1E7 | 2 Japanese / 4 ASS | Invalid sid 3 → 2 / 3 default ASS; content difference unverified. |
| Voltron S1E2 | 2 English / Off | Keep. |

Implementation in `jellyfin.rs` and `decider.rs:18-60,145-218,222-390`:

1. Parse `OriginalLanguage` (106/108 movies and series), stream `IsOriginal`, raw titles and disposition flags. Prefer series language for episodes (Mr. Robot series `en`, episode “Spanish”). Normalize supported ISO/region aliases, `jpn/ja`, `kor/ko`, `fra/fre/fr`, `eng/en`, `cn/yue/cmn/zho/chi/zh` as a Chinese family **retaining dialect**. Prefer Cantonese/yue title for `cn` over Mandarin when distinguishable; `zho` alone doesn't prove Cantonese. Normalize PGS, SRT, VTT and ASS aliases for matching.
2. Remove `genre_anime || has_ass || has_jpn` after requiring Japanese. Exclude commentary/descriptive variants when main audio exists. Rank matching original dialect/language, original flag, credible untagged original, English if known original absent, default. Without metadata use corroborating origin/genre and default, not any Japanese dub. Break same-language ties by channels, known lossless profile (include `pcm_*`, don't assume all DTS lossless), default, lowest index.
3. For English audio prefer Off except English forced/foreign parts when warranted; honor accessibility preferences including SDH. For foreign audio prefer full English dialogue, then plausible unknown-language translations if no English exists. Don't silently choose unrelated languages. Distinguish explicit signs/songs-only (including “Sings/Songs”) from weak forced flags; a forced-only flag can be wrong. Token boundaries for CC, SDH, dub/dubtitle, commentary. Rank full over partial, avoid dub transcripts, then embedded ASS 30, SRT/VTT or ordinary external ASS 20, PGS 10, SDH −15 unless requested. Then full/dialogue label, nonsecondary, default, embedded, lowest index. Preserve real styled ASS; sidecar extension alone doesn't prove typesetting. Never use last-max tie behavior. No usable English in 32 replay cases: expose that fact.
4. Ask `pplx-decider` only on genuine unresolved semantic ties, bounded by startup budget. Restrict to offered candidates, validate finite probabilities, membership and slot; `s_none` only if offered. Malformed 200, unavailable key, timeout or empty result returns `Ok(None)` and deterministic fallback, not first audio plus Off. No model selection after a user revision. Mock the provider in tests.

Additional regression fixtures: Parasite Korean TrueHD / #6 → #4 default PGS; Code Geass #4 → #3 full PGS; Lain #4 Songs + Signs → #3 default forced-flagged candidate (verify dialogue before asserting full); Kill la Kill and BOCCHI #0 X must load rather than signs/nothing; Scissor Seven English dub → Chinese + full English, or Japanese → English/Off where Chinese absent. In the Mood for Love #0 X instead of embedded forced ASS; Chungking Express Chinese/#3 unchanged; Mandalorian and Grogu external #0 → #6 foreign parts; Dune 1/2 and Jerry Maguire untagged English → Off. Avoid title-specific runtime exceptions.

## Playback lifecycle, devices and rendering

* Mirror `mpv_event_end_file {reason: c_int,error: c_int,playlist_entry_id: i64,playlist_insert_id: i64,playlist_insert_num_entries: c_int}`. Keep `keep-open=yes` for held frame: natural EOF then has **no END_FILE**, so observe `eof-reached` for the matched loaded entry too. Reason 0 or held EOF is only a candidate. Reason 2 stop/replace, 3 quit, 4 error, 5 redirect and unknown never advance. On matched error mark failed/inactive and publish terminal snapshot. Never consume stale entry events.
* `PlaybackEnd = Finished | Incomplete | Failed(String)`. Require current loaded entry, EOF evidence, valid finite near-end position and duration, no pending seek, explicit stop, known truncation or transport error. Initial tolerance `min(5 s, 2% duration)`; test and tune. A cut at 11.6/30 s yielded EOF too. Unknown duration or insufficient progress → Incomplete, offer resume/retry. A near-end disconnect indistinguishable from EOF is **unproven** without proxy integrity evidence; propagate short/failed bodies and avoid advancing on uncertainty. Treat deliberate scrub-to-end as manual unless product explicitly opts in. Preserve last good time when unavailable. Don't report loading/failed zeroes.
* App consumes Finished once per load under auto-next policy. Queue first, otherwise freshly resolve successor of the **played episode**, not the series' prior resume target. Use one acknowledged transition; `api.rs:795-817` already emits play on pop, don't launch twice. Never advance on `episode.completed` (repeats from 92%). Clear held end on seek-back and cancel pending countdown. Restore desired pause only after matched load: early unpause left 22/25 replacements paused, late unpause 0/25 in probes. Buffering includes opening, initial seek until restart, seeking and `paused-for-cache`, independent of user pause. Set `cache-secs` along with readahead for bounded buffering (`5` measured ~5.04 s), respect byte limits.
* Validate output device by stable ID; observe full device-list changes even at equal length. Pass current `audio_policy` on each load. System default follows `auto`; pinned/last-manual follow explicit policy. Remember actual aid before switch, verify device property, `current-ao` and preserved aid, restore `auto` **and aid** if opening fails. Null fallback isn't audible success. A bad PipeWire target can still show PipeWire, so label unverified routing honestly. Move settings save/toast after verification. Test real hotplug.
* Explicit `sub-ass-override=no` when respecting ASS/SSA, `yes` for deliberate override, don't inherit default scale. Test plain SRT/VTT scale/margin and concurrent ASS. Reset secondary and delay every file.
* Keep `vaapi-copy,nvdec-copy,auto-copy` with software fallback, pin VAAPI to EGL render node, log actual `hwdec-current`. Intel renderD129 worked with VAAPI; NVIDIA renderD128 used NVDEC in H.264/10-bit HEVC probes. Copy modes use host memory. Only DMA-BUF handoff to Rune is zero-copy. In `lib.rs:593` retain `frame_due` across a 40 ms slot miss, retry without losing the final paused frame; don't overwrite in-flight slots. Guard partially initialized EGL/GBM resources in `dmabuf_pool.rs:178-218` on every early return. Real Rune surface/fence behavior remains to be tested.

## Landing and evidence gates

1. Core DTOs/map and reversible DB migration first. Test JSON omissions/unknown fields, old snapshots, independent slot patches, duplicate metadata, changed source layout, `Off` vs unknown, legacy Nichijou migration, stale inference/write races. Update `db.rs` inheritance tests and `runefind/tests/api_tests.rs` with isolated fixtures and no provider credentials.
2. Ship source-pinned proxy/cache and player observation together. Local mock upstream: missing DeliveryUrl, wrong source/extension, 404/500, oversized response, offline cache hit with network disabled, cancellation/deletion and revision drift. Real libmpv headless integration: A→B rapidly, pre-load events, overflow recovery, duplicate/late adds, mixed embedded/external dual subs, selection during load, stop and restart. Assert private URLs absent from snapshots/logs.
3. Wire both pickers, CLI and progress before enabling persistence. **Release test:** resume Nichijou with 4/2, see English non-HI SRT cues and matching active dot, switch to English ASS #0, click again, verify same sid and no Off, switch back to #2, restart and advance across layouts. Assert actual mapped progress 4/2, not mpv IDs. Simulate rejected switch, delayed reply, failed DB write and rapid opposing picks. Confirm no false toast, stale dot, sibling erasure or unrequested overwrite.
4. Gate inference changes on all table fixtures. Exercise natural EOF, truncated HTTP, 404, stop, redirect, replace, seek-back, 25 consecutive transitions, audio loss/recovery and held-frame starvation. Run `./check`, then physical laptop tests for GPU, ASS and audio routing. No Stage 2 build or end-to-end fix claimed here.

Reference contracts: [mpv input](https://github.com/mpv-player/mpv/blob/v0.41.0/DOCS/man/input.rst), [client ABI](https://github.com/mpv-player/mpv/blob/v0.41.0/include/mpv/client.h), [Jellyfin subtitle controller](https://github.com/jellyfin/jellyfin/blob/v12.0.0/Jellyfin.Api/Controllers/SubtitleController.cs), [stream probing](https://github.com/jellyfin/jellyfin/blob/v12.0.0/MediaBrowser.Providers/MediaInfo/FFProbeVideoInfo.cs), [session manager](https://github.com/jellyfin/jellyfin/blob/v12.0.0/Emby.Server.Implementations/Session/SessionManager.cs).
