# Division 3 · From the shelf to the screening

Stage 1 blueprint against `0c7f033`. Paths below are relative to `crates/runefin-app/src/` unless qualified. This is an implementation plan, not a claim that the proposed UI has shipped.

**Acceptance journey:** filter Movies with `/`, move to a print, tap `v` to inspect it, open a director, browse a second film, then back out to the same filtered poster. Space starts that print without opening Detail. On Shows, the episode named by Peek must be the one that starts. `g y` opens a channel feed, never a grid of season folders.

## 1. Shared contract and ownership

`App` owns navigation, input and view state. `runefind` owns catalog identity, saved preferences and mutations. The player owns actual playback. Keep one integration owner for `state.rs`, `main.rs`, `client.rs`, `overlays.rs` and `views/mod.rs`. Reuse `theme.rs` paint, `serif`, `sans`, `num`, `mono`, `plate`, `still`, `backdrop`, `card_art_spec` and the existing bridge. Do not change the shared Rune checkout.

The atomic selection is **one visible item ID within one route**, not a DB index. The audited local snapshot has 71 movies, 36 shows and 28 YouTube videos; an episode can have 46 subtitle streams. Materialize these grids locally. Keep artwork and track work off the UI thread. No network calls from view builders.

### State and lifecycle

| Proposed type or function | Contract |
|---|---|
| `BrowseFrame` | Route, selected ID, scroll anchor and offset, query, facets, sort, Peek visibility, focus zone, season number, episode ID and action key. Store values, not widget handles or cloned media trees. |
| `App::{navigate,enter,go_back}` | Split entry effects out of `navigate`. Push a frame for Detail, Person and Studio drill-ins. Back pops without pushing, falling back to Home. A fresh top-level navigation clears drill-in history. Keep `prev_route` for Player/PiP only. Restore the underlying frame on stop or minimize, including the direct assignments in `ReadyToPlay` and `stop_playback`. |
| `LoadKey { slot, entity, generation }` | Tag bridge requests **and** successes/failures for Library, Peek, Detail, Person, Studio, track preview and missing works. Increment per slot on replacement, retry or exit. Accept only the current key and matching route/ID/name. A → B → A rejects the first A. Never put an unmatched Peek result in `App.detail`. |
| `LoadState<T>` | Idle, loading, ready (including empty), failed with retry. Retain data during refresh only for the same entity. Do not show old titles beneath a new heading. Failures must end loading; today several `handle_req` branches silently return. |
| `BrowseFocus` | Grid, toolbar, Peek actions, Detail actions, episodes, credits, missing results. Keep one active zone, a persistent selected ID and a separate visible keyboard focus indicator. Restore by stable key after a modal closes. |

`DaemonBridge::spawn` runs requests concurrently. Keep generation keys local to the app bridge, not the HTTP schema. On `sync.updated` → `refresh_home`, refresh the visible library, collection or Detail too. Reconcile by ID after data arrives, then request scroll restoration **after layout**. A missing item falls back to the first visible result; an empty result disables item actions and clears Peek data. Revalidate on return from playback.

### One dispatcher for pointer and keyboard

`main.rs::on_key` and focused elements call the same action helpers. Keep Ctrl/Cmd+K and modal ownership first; open pickers, editors and text composition consume their own keys before `g` chords or browsing. Cancel an armed chord when entering text. Fullscreen Player retains Space, `s` and clip brackets. Handle browse keys only on the relevant routes, with no command modifiers. Allow repeats for movement only.

| Context | Behavior |
|---|---|
| Grid, including collections and YouTube | Arrows or `h j k l` move. Single press selects immediately, double press opens Detail once. Enter opens. Space plays. `q` queues, `d` downloads. |
| Library | `/` focuses the mounted filter. `v` toggles Peek without moving selection. Tab enters the open action rail; Shift+Tab returns. |
| Action rail | `h/l` or left/right select the previous/next enabled action in reading order, clamped. Enter activates exactly once. Tab continues to credits and other controls. |
| Detail | `j` enters the seeded episode; `k` above the first row returns to actions. `[` / `]` switch seasons. Enter on an episode plays that row. |
| Person / Studio | `s` starts an explicit missing-works lookup when available. Only local titles accept Space, `q`, `d`. |
| Escape | Dismiss top overlay/chord first, then focused filter (clear and blur), rail/credit focus back to its origin, open Peek, active filters, then drill-in Back. No implicit navigation while editing. |

In browse context, Space on a **different** target starts the selection even with PiP active. On the same active item, toggle pause; a series matches its active episode by `series_id` unless a specific episode was selected. Outside these routes preserve existing player behavior. Focused buttons use native activation; focused grid cards need their own Enter/Space handler because `on_press` can run before window shortcuts. Consume handled events once and ignore repeat activation. Update `main.rs::footer_hints` and `overlays.rs::shortcuts_panel` together, prioritizing the current zone at narrow widths.

### Resolve actions before dispatch

Add `ItemDetailPayload::play_target() -> Option<&MediaItem>` in `runefin-core/src/models.rs`: Series → `next_episode`, Movie/Episode/Video → itself, otherwise none. Never fall back to playing or downloading a container. An Episode's `next_episode` is **not** its own play target.

* Grid and Peek open the catalog ID. For Space, Q and D capture the action, selected ID and **displayed playable ID** at activation. Dispatch that exact episode once, even if progress changes before load. Only resolve a Series ID when no concrete target is known: fetch matching detail on explicit intent even with Peek closed, cancel if superseded, and use `play_target()` once. `client.rs::DecideTracksAndPlay` must not follow `next_episode` on a concrete episode. If the named episode disappears, report it rather than silently substituting another. Never wait for artwork, preview or prewarm before playing.
* Detail actions use the seeded target for Play, Queue and Download. Episode-row shortcuts use that row. Mark Watched, Identify and Refresh operate on the named Detail item. Label series-wide operations and episode-specific buttons explicitly.
* Preserve existing `App::play_item`, `QueueAdd`, `DownloadAdd` and player load paths. Do not route selection through the palette or mutate playback while browsing.

## 2. Library: one measured grid and one projection

Replace the two width estimates in `state.rs::compute_lib_cols` and `views/library.rs::poster_grid` with `fit_grid(inner_w, wide) -> GridFit { cols, card_w }`. Measure the actual scroll viewport after sidebar and any docked Peek, subtract 24 pt padding per side **once**. Store width per surface via `on_layout_tx`; ignore changes under 0.5 pt. Use a shell estimate only before first layout. Pass the same fit to render, movement and scroll targeting, including `views/syncplay.rs` and `view_collection`. Never subtract the library pane on other routes.

```text
gap = 12; minimum = wide ? 260 : 168
w = max(1, floor(inner_w))
cols = max(1, floor((w + gap) / (minimum + gap)))
card_w = floor((w - (cols - 1) * gap) / cols)
height = wide ? round(card_w * 9/16) : round(card_w * 3/2)
```

Allow one column when space is tight. No seven-column cap. At 708 pt inner width this gives four 168 pt posters or two 348 pt videos. Measure `body_w` on the full library body **before** the Peek split. Dock only if `body_w >= 356 + separator + 48 + 2 * minimum + 12`; otherwise use a right-hand overlay at most the body width, with dismiss and focus return. Only `fit_grid` reads the post-split scroll width. Never feed that width back into the docking decision.

* `views/mod.rs::card_at_width`: use stable `{prefix}-card-{id}` keys. Replace the `prefix == "lib"` selection special case with explicit selected ID and action context. Keep `on_press` idempotent and `on_double_press` separate. No scroll or reflow on first click. Keep native tab activation in sync with the selected ID.
* Left/right flow by one item. Up/down use the current row and preferred column; stay put if the destination row does not exist, clamp within a short final row, restore preferred column on return. Resize retains ID. On keyboard movement use existing `scroll_to_pending` / `scroll_into_view_in` with a 24 pt margin. Selection changes instantly; animate only the existing rim, never card dimensions. Respect reduced motion.
* Keep exact image boxes when loading or missing. Below the poster: title and year. Partial progress only, offline dot only for completed local copies. Use the same art tuple for render and prefetch; prioritize visible rows and one adjacent row.

### Toolbar and data

Fetch `FetchLibrary { unwatched: false, sort: "title", filter: "" }` once per cinema library entry or invalidation; use `"recent"` for YouTube. Keep canonical items separate from `visible_ids`. Rebuild the projection on data or filter changes, not per card. A single `mutate_library_view` retains the selected ID if still present, otherwise selects the first result. Use this projection in `view_library`, `move_selection`, `selected_item_id`, clicks, Peek, counts and prefetch.

1. Keep `lib-filter-input` mounted. `/` focuses it. Filter immediately on change, with no HTTP per keystroke. Enter commits and blurs without opening a title; a nonempty query is not proof of focus. Replace the `search_bar.is_active()` typing guard with actual input focus. Escape and Clear recompute the same projection. Restore on Back, reset when switching libraries.
2. Match normalized title, original title, genre, studio and channel. AND the query with unwatched, genre, year and codec. Normalize Sci-Fi / Science Fiction. Build options from the full library, not the shrinking result. Offer exact years up to six distinct values, decades otherwise. Hide dimensions with fewer than two choices.
3. Render three quiet inline picker pills with current value, All and a shared Clear action. Pass `&mut layer` through `main.rs::view` for picker overlays. Use `.flex_wrap()` for containers. Show `12 / 71` when filtered and a clearable no-match state. Sort by title, recent import descending, year descending or runtime ascending with name and ID tie-breaks; YouTube overrides recent below.
4. Series have no streams. Add defaulted `video_codecs: Vec<String>` to `MediaItem`. In `runefind/src/db.rs` derive distinct video codecs per series from episodes at sync or cache rebuild, invalidate on episode changes, and attach to `library_items` in bulk. Match any codec for mixed shows (9 of 36 sampled). Do not scan episode JSON per keystroke. Use `#[serde(default)]` for new collection fields: `hydrate_item` silently drops incompatible payloads.

## 3. Peek: a compact right-hand dossier

Replace the body of `views/library.rs`'s Peek, retaining `v`, `sync_peek_for_selected_library_item` and the existing action keys. Use a hairline separator and 20 pt insets. Pin actions outside the scrolling body so a long title or cast cannot push Play away.

```text
356 pt · panel stock, subtle artwork tint
  16:9 feathered still, edge to edge
  Source Serif 4 title
  2017 · 2h 44m · ends at 23:41
  4K · HEVC · 10-bit · DV · HDR10
  track brain     JPN 5.1 · ENG ASS
  synopsis, up to five lines
  Director / Studio / Cast, wrapped clickable names
────────────────────────────────────────────
  Play        Open Detail
  Queue       Download
```

**Timing.** On selection clear the old dossier immediately, show cached art and local facts, coalesce detail fetches after 90 ms of movement. Request `Backdrop:800` and `card_art_spec(item, true)` fallback. After 250 ms settled and a valid target, schedule at most one preview and prewarm per target/signature, respecting offline and prewarm preferences. Cancel timers on hide or navigation. Use `main.rs::poll`'s time and a scheduled wake, not a frame loop. Explicit actions bypass dwell.

**Material.** Land the neutral layout first. In `client.rs::FetchArtwork`, compute a reusable tint off-thread on decoded artwork, keyed by artwork identity including image tag. Sample a 32×32 lattice in Oklab, ignore transparent pixels and lightness outside 0.08–0.95, weight by alpha × (0.15 + chroma). Average a/b, cap chroma at 0.075, map to L 0.30 dark or 0.86 light. No usable pixels → neutral panel. In `theme.rs` fade this tint from 55% to 18% to zero behind the plate only; feather the still's lower 48% with a separate image mask. Compare against neutral stock side by side in both themes; preserve untinted artwork, text ground and registers. Add `ArtworkFailed { cache_key }` to release inflight keys. Worker pixels before first paint are unproven; if unavailable use neutral stock and derive from the decode buffer instead.

**Register.** Take title, synopsis and credits from the parent, technical facts from `play_target`. Extend `MediaItem::video_badge` to distinguish `DOVIWithHDR10` and `DOVIWithHDR10Plus` from plain DV. Calculate local `ends at HH:MM` from remaining seconds for partial watches or runtime for a fresh play, divided by effective positive library speed; omit unknown duration. Refresh at minute boundaries only while visible.

**Track preview.** Share `track_label(item, decision)` with Detail. Validate `stream_signature` for automatic decisions and validate stream type plus index even for overrides. Resolve saved series choices against the requested episode, not the cached decision's originating ID. Show a marked local estimate from `decider::heuristic_decision` while awaiting a valid live result; no streams → omit. Normalize `ja/en` → `JPN/ENG`, absent language → `UND`, 1/2/6/8 channels → mono/2.0/5.1/7.1, SubRip → SRT, PGSSUB → PGS. Explicitly disabled subs → `SUBS OFF`; invalid indices are not a decision.

`GET /tracks/{id}/decide` can call a provider and save a series-wide decision. Do not fire it on every hover. Add a preview mode to `runefind/src/api.rs::get_track_decision` sharing its cache/override validation, with no persistent writes, provider use only under configured policy, and deduplication by target/signature. Return `TrackPreview { key, requested_id, signature, decision }` through the bridge. Reject late replies and invalidate on override. Existing playback remains authoritative. Keep the line height fixed on pending/failure.

**Credits.** In `views/mod.rs::credits`, group and deduplicate by role and identity. Compact caps: 2 directors, 2 studios, 6 actors/guest stars. Use `.flex_wrap()` for chip rows, truncate individual long names within available width, expose the full label on focus. Mouse and keyboard navigate to `Route::Person` or `Route::Studio`. Render no empty headings.

## 4. Detail: the cinema program

`views/detail.rs::view` should read only a matching payload. Build `detail-scroll` as hero → rail → ruled register → synopsis and credits → season strip → rows. Only the backdrop bleeds to the sheet edges. Use 28 pt text gutters, 8 pt action gaps and the existing warm accent for focus/progress.

* **Hero `det-hero`:** measured body ≥760 pt: 372 pt band and 176×264 poster; below that: 300 pt and 120×180. Reuse `Backdrop:1280` and left/bottom vignettes. Add a separate inert radial glow behind the poster using the shared tint, strongest near (16%, 62%), fading to zero. Lift only this poster with a deeper local shadow. Keep long headings in flow on narrow screens rather than clipping controls.
* **Actions:** `DetailAction::{Play,Queue,Download,Watched,Identify,Refresh}` in a `.flex_wrap()` row below the fixed band. Map click and keyboard to `run_detail_action`. Default focus Play, 2 pt visible focus rim, `h/l` work through wrapped rows. Preserve `det-identify` for dialog focus return. Show `Mark watched` / `Mark unwatched` and the actual episode code on target-sensitive actions.
* **Register:** retain `catalog_register` for year, runtime and master. Add stacked audio, subtitle and track-brain rows. Chosen stream first, then default, then first available. Deduplicate languages, show four plus `+N`, use display title when language is missing. Put the reason on its own line. Full credits add writers and character roles to the shared compact groups.
* **Seasons:** derive sorted distinct season numbers from nonempty episode groups, preserving zero as Specials, missing number as 1. On first matching payload seed by target episode ID and season, not index zero. A refetch keeps the user's episode if present. `set_detail_season` handles clicks and brackets, clamps at ends, restores the last selected episode per season or first row, focuses episodes and prefetches up to 12 stills. Hide the strip if no episodes.
* **Glide:** implement `det-seasons` locally as a horizontal scroller. The pinned `TabBar` disables gliding. Move a single 2 pt `season-rule` using matched in-place motion (`motion::SNAPPY`), snap under reduced motion. Scroll the selected tab into view. Keep an instant underline fallback if matched motion fails inside a scroller.
* **Episodes:** 176×99 still (128×72 compact), code, title, two lines of synopsis, duration, watched marker and optional `12 chapters` / `intro 1:30` pills from actual chapters and Intro segments. Replace, rather than stack, the standard progress bar with a 4 pt rail: segment bands, played fraction, chapter ticks. Clamp all fractions, skip invalid ranges or runtime ≤1 s. Hide row Q/D buttons on narrow screens, keep shortcuts. Scroll keyed rows into view and return to `det-hero` on `k` above row zero.

### Mutation boundaries

`client.rs::SetPlayed` must await a successful POST before refetching Detail. `runefind::post_played` can queue offline changes; show local/pending status rather than claiming remote sync. Do not infer that every episode changed from a series-row update. Refresh episode data on sync and after playback. Surface failure, preserve selection, and disable duplicate submits.

`AdminItemRefresh` invokes Jellyfin with replacement of metadata and images. Require explicit confirmation naming the item and consequence; cancel on Escape, target change or navigation. Identify must preview the selected match before applying. Enforce permissions at the daemon, not merely via hidden controls. Check HTTP status before toasting. On acceptance say “refresh requested”; refetch after sync. Invalidate changed art in **both** daemon disk and app memory caches via image tags or targeted eviction. The current ID/kind/width keys alone can retain stale art.

## 5. YouTube / Pinchflat

**Read-only catalog evidence, not a live Jellyfin guarantee:** tetrapod's `YouTube` library `34f331a89ce405e2b877d68d5ee4d4a2` contains one channel Series `fb8f368a88d7833cf5fa64dea8eee920` (`yuyuslivestreamdiary`), three Seasons including empty 2024, and 28 Episodes. All have `premiere_date`, primary art and lowercase `provider_ids["youtube"]`. Import day is identical. Dates span 2025-01-04 to 2026-07-07; durations span 0:28 to 14:38. The episode number encodes month/day plus sequence. Never display `S2026E70700` as a human title. These IDs are fixtures, not dispatch logic.

1. Dispatch `Route::Library(id)` by `LibraryView.is_youtube` to new `views/youtube.rs`; register in `views/mod.rs`. Keep `g y`, existing grid keys, filter, Peek and selection behavior. Group returned Episode/Video rows by `series_id`, label with `series_name`, support ungrouped videos. Render channel art, name, count, latest upload, speed and Play latest. Bind Play latest to the displayed newest upload's concrete ID, independent of grid sort and the Series resume policy. Add channel choices only when needed.
2. In `runefind/src/db.rs::{list_libraries,library_items}`, count videos instead of Series, include channel in search, and map YouTube recent/date to `COALESCE(json_extract(payload_json,'$.premiere_date'), date_created, '') DESC, COALESCE(episode_number,0) DESC, id ASC`. Keep app projection identical. Offer Newest, Title, Runtime; store sort apart from Movies. In `item_detail` use newest-first channel order, resume in-progress before newest unwatched, and next older for an individual video. Keep channel uploads out of episodic `next_up`; preserve Continue Watching.
3. Add shared `MediaItem` upload/context labels in core and use in `state.rs` load subtitle, Home, Detail and Player. Format the date portion directly, avoiding timezone rollover. Never label import time as upload time. Strip invisible-only titles (one is U+200E), fallback `Untitled · Jun 15, 2026` using the actual date. Put title above `channel · upload date`.
4. Reserve 16:9 plates. Source videos are 27 × 4:3 and one 3:2; contain uncropped images on neutral side mattes, never stretch. Verify actual thumbnail aspect separately. Prefer episode Primary 480. Put `format_duration` at lower right above progress, offline dot upper right and verified SponsorBlock count upper left.
5. **Speed:** use existing `/prefs/speed/{key}`, `SaveLibrarySpeed` and `views/player.rs::popover_speed`. Add a keyed preference read when entering the feed; show the saved value, not unrelated `playback.speed`. Current unsaved fallback is 1.0. Proposed `default_speed("youtube") = 1.5`, cinema 1.0; apply only for absent preferences in `db.rs::get_library_speed`, API and client fallback paths. An explicit saved 1.0 wins. Retain last known speed during transient errors. Update the indicator after a confirmed save and test alternating libraries.
6. **SponsorBlock:** `get_item_segments` currently fetches on playback. Add daemon cache `(video_id PRIMARY KEY, segments_json, fetched_at)` populated using `ecosystem::extract_youtube_id`. Use a bounded, opt-in stale refresh after sync (24 h TTL, max two concurrent); never issue one network call per render. Distinguish 404/empty from timeout/5xx, retaining stale good data on transient failure. Reuse the cache in playback; respect disabled/offline settings. Hydrate an optional defaulted `sponsor_segment_count` in bulk. Count only Sponsor, SelfPromo and Interaction, show `SB 2` only for positive known counts. Live segment availability is unproven.

## 6. Person and Studio archives

Replace the generic `views/library.rs::view_collection` heading with Back, distinct credit kinds or “Studio”, a serif name, then e.g. `5 films · 1 series · 2010–2024 in archive`. Count distinct title IDs, not credits. Derive roles from matching `PersonCredit.kind`; omit unknown years. Show distinct loading, retry and “No titles by … in the archive” states. A guest credit may have no parent title.

* Pass a guarded matching `PersonPayload` from `main.rs::view`, not `unwrap_or(&[])`. Extend `selected_item_id`, `move_selection`, `open_selected` and `play_selected` to both routes. Key `coll-scroll` and `coll-card-{id}`. Share the measured poster grid without Peek subtraction. Back restores the exact referring frame and chip.
* `runefind/src/db.rs::{items_by_person,items_by_studio}` currently search joined strings. In the audited snapshot “FOX” found five titles but only one exact match. Match normalized whole credit/studio names in structured data. Add exact mode for archive requests to `/people/{name}` and `/studios/{name}`; retain partial CLI search behavior. Encode path components and test punctuation, `%`, `_` and same-name collisions.
* **Optional `Search Seerr for missing works by …` (`s`):** local archive ships independently. Do not prefill the palette: `ecosystem::seerr_search` discards person results and `commands::run` can immediately submit a request. Hide or disable with configuration help if no key is configured, as observed on the local daemon.
* Proposed daemon `GET /people/{name}/missing` and `/studios/{name}/missing` return `{name, items, truncated}` plus explicit unsupported/ambiguous/error states. Verify deployed Seerr support first. Candidate upstream flows: `/search?query=…` → exact person → `/person/{id}/combined_credits`; `/search/company?query=…` → exact company → `/discover/movies/studio/{id}?page=N`. Studio results are movies only; cap at five pages and label truncation. Never equate Jellyfin person IDs with TMDB IDs. Resolve names by overlap with local titles or ask for disambiguation.
* Merge cast/crew, omit Self, dedupe by `(media_type, tmdb_id)`, exclude available and owned titles across the full catalog using case-insensitive provider keys. For missing IDs flag uncertain title/year matches for review. Sort newest first. Display text-only results in a separate focus zone. Enter shows a confirmation, not an automatic request. Block unavailable, pending, blocklisted and unknown statuses. Send `SeerrRequest` only on confirmation; add a keyed response, disable repeats until completion, expose errors and retry.

## 7. Landing sequence and evidence

1. Land ID-based navigation, load guards and the shared action resolver first. Wire `on_key`, focus return and hints together. Preserve unrelated Player, Home and SyncPlay behavior.
2. Land measured grid, projection and local archive, then shared artwork/credits/register and both rails. Coordinate daemon codec rollups and preview policy before enabling those fields.
3. Land YouTube labels/order and speed, then cache-backed SponsorBlock. Gate Seerr separately on deployed capability. Coordinate admin mutation and artwork invalidation with daemon owners.

| Proof surface | Required checks |
|---|---|
| Pure functions and in-memory DB | Sweep inner widths 1–2600 for both shapes, no overflow and remainder smaller than column count. Test AND filters, alias and mixed codecs, sort parity, legacy JSON hydration, exact FOX/Tom Holland vs substring CLI, same-day uploads, invisible title, negative UTC offset, 0:28, independent speed including saved 1.0. |
| `state.rs` and `main.rs` channel fixture (see `overlays.rs` tests) | `/` → type → Enter → `j` → Space plays the filtered ID exactly once. Focused-card Space, double-click and repeat suppression. Resize a ragged row across both docking thresholds in both directions; assert layout settles. Change next episode between press and load; still play the named episode. Play latest beats an older resume. Detail → Person → Detail → Player → Back restores each anchor. Out-of-order A/B/A, failed retries, late Peek on Detail, rapid movement triggers one settled preview/prewarm. |
| Dossier and program | Wrong-type stream indices, override, signature mismatch, 46 subtitles, no streams, DV/HDR hybrids, ends after midnight, unknown runtime, neutral art. Specials plus next episode in S2, refetch while on S3, brackets in Player vs Detail, no chapters, malformed progress. Canceled Refresh sends zero requests, confirmed sends one, HTTP error never reports success. |
| Stubbed services | SponsorBlock 200/404/500/timeout, TTL, disabled and offline. Seerr unconfigured, ambiguous, truncated, owned, blocked, duplicate submit. Test without real requests, external credentials or live metadata replacements. |
| Headless and visual | 760×520, 1040×720, 1360×860 and 2560 wide; sidebar and Peek on/off, dark and paper, reduced motion, focus, loading, empty, error and missing art. Verify no clipped controls, intact 2:3/16:9 slots, real chip activation, visible scrolling focus and season underline mid-transition and at rest. |

Run `./check` after implementation. Capture `RUNEFIN_SCENE=detail RUNEFIN_ITEM=<id>` for a film and a multi-season show, plus the full acceptance journey. Verify the daemon build before live checks: the audit observed an older deleted binary holding port 7878 and a service restart conflict. Use an isolated test daemon or coordinate with its owner; do not stop shared processes. Rendered layouts, live Seerr compatibility, thumbnail fit, matched-tab glide and actual playback speed remain unproven until Stage 2.
