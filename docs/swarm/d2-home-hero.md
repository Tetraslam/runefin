# Division 2 · Home and media cards

Stage 1 implementation blueprint. Paths below are relative to `crates/runefin-app/src/` unless named otherwise. Proposed symbols and tests are implementation targets, not shipped behavior.

**Release gate:** with Kung Fu Hustle on Home and Resume lit, press `l` once. Details alone lights up. Press Enter. The matching detail page opens once, without starting playback. Repeat with Right, with the pointer parked over Resume, and after a same-title refresh.

## Contract and ownership

The unit of interaction is one action on one visible item occurrence. The daemon owns catalog, progress, queue order and download truth. `App` owns the displayed snapshot and logical focus. Each render derives labels, keys, artwork requests and action targets from that snapshot. A render never enqueues a mutation. A response cannot silently redirect an already targeted click to a new item in the same slot.

Design against a queue containing the same episode twice, an item repeated across shelves, missing imagery, a partial catalog and a refresh while a user is navigating. Keep Home's bounded previews separate from full collections. Changes to daemon payloads are additive; tolerate older responses. Do not change playback consumption or remove queue entries implicitly.

## P0 · Fix the hero before restyling it

`main.rs::on_key` already maps `l` and Right to `move_selection(1, 0)` and `h` and Left to `move_selection(-1, 0)`. `state.rs::move_selection` gates horizontal movement on `home_shelf > 0`, excluding the hero. `open_selected` always plays on shelf zero. `views/home.rs::hero_band` always draws the highlight and Enter hint on Play. Fix all three together. The first patch can use `home_shelf == 0`; replace that predicate with `HomeShelf::Hero` in the shelf refactor.

Add `App.home_hero_btn: usize = 0`. Keep one ordered action table for stable keys, labels, accessibility, hints and dispatch. `activate_hero(index)` validates Home, current hero and range, stores selection, copies the target IDs before mutating state and executes exactly one action. Pointer handlers also validate their captured hero ID. Do not keep separate navigation logic in closures.

| Index | Existing element key | Enter or click |
|---|---|---|
| 0 | `hero-play` | `play_item(item.id, None)` for Resume/Play, using the existing playback resolver |
| 1 | `hero-details` | `navigate(Route::Detail(detail_id))`; use the episode's series ID when available, otherwise the item's own ID |
| 2 | `hero-queue` | `send(DaemonReq::QueueAdd(item.id))` |
| 3 | `hero-dl` | `send(DaemonReq::DownloadAdd(item.id))` |

**Focus handoff in `main.rs` and `state.rs`:**

1. Keep existing palette, modal, chord, typing, modifier and player precedence. In particular `g h` is navigation. Only handle plain browsing input with an actual hero. A horizontal key on the hero returns handled, sends no action and never modifies the shelf column.
2. Map `tx.focused()` through the action keys. When Tab or Shift-Tab enters a hero control, mirror that index and Hero section into logical selection using the focus transition, not hover. Suppress spatial glow while another control owns native focus. When spatial input takes over, first adopt the native target (including a Tab-focused shelf card), then `tx.blur()` to remove the stale ring. For the hero use `home_hero_btn = (home_hero_btn as isize + dx).rem_euclid(4) as usize`. Left from Resume lands on Download. Horizontal movement stays cyclic even when the buttons wrap visually.
3. Route Enter exactly once: for a native hero key use its mapped index, otherwise `open_selected` on Hero delegates to `activate_hero(home_hero_btn)`. Use application dispatch for hero Enter, not a second native Return binding. Native card/header Return activation must consume the event before spatial fallback. Ignore held Enter repeats, including after the first press navigates. Keep Space as play/pause, `q` and `d` as direct item commands, subject to the same eligibility checks. A pointer click selects its own occurrence before dispatch; pointer hover never overrides a key.
4. Reset to 0 on initial Home entry, actual transitions between Hero and cards, and replacement/removal of the hero ID. Clear stale native hero focus on replacement. Preserve index for same-ID refreshes, redraws, Up at the top and a no-op Home navigation. Reconcile direct route assignments such as `stop_playback` through the same Home entry helper. Returning from View all restores its originating shelf instead. `j`/Down skips empty shelves; `k`/Up back to Hero reveals the rail.
5. All four controls are focusable and named. Render only the active control with a 2 pt accent outline, contrasting inner edge, soft 18 pt tungsten glow and Enter cue. Reserve border and cue width on every button so selection never nudges neighbors. Dim the primary fill when Details, Queue or Download is active. Update `footer_hints` and `overlays.rs` shortcuts with `h/l` or arrows and the current Enter verb. Never leave a second Resume halo.

## `hero_band` composition and clock

- Break out of shelf gutters to a full panel-width, 440 pt clipped frame. Retain the 32 pt inner inset and 26 pt bottom pad. Use the Hero art plan below. Scope changes to Home rather than changing every `backdrop` consumer.
- Paint in order: fallback field, cover artwork, lower-left ambient ellipse, left and bottom vignettes, then controls. In `theme.rs::hero_glow`, sample nine evenly spaced Oklab interpolants between the dark field and muted theme accent, convert to display color and taper opacity from 0.20 to zero. Center at `(14%, 92%)`, radii about 560 × 300 pt. Precompute on theme change. Use charcoal horizontal stops at 0/35/70/100% with alpha .82/.57/.12/.04 and bottom-up stops at 0/25/60/100% with alpha .95/.62/.12/0. Keep ivory text on the dark image mat in either theme. Check contrast on snow and night scenes.
- Bottom align a concise contextual line, cleaned Source Serif 4 title (44/50, weight 600, two lines, max 740 pt), optional two-line overview, progress/time and rail. Follow the item copy rules below. Keep codec/track facts quiet and reserve their row. Use a real wrapping flex row with 9 pt gaps; narrow layouts hide overview first, shrink display type, then use two action rows without clipping. Keep labels, order and hit targets at least 40 pt tall.
- Resume for an unplayed item beyond 10 s with time left. Prefer matching active playback telemetry, otherwise catalog position. Clamp to finite positive duration; played/restart uses zero. Draw a 320 pt maximum, 3 pt progress track and tabular `1h 19m left · ends at 22:21`. Compute local end from the **unrounded** remaining seconds at 1× (divide by known positive speed when active). Omit estimates for unknown duration; do not decrement paused catalog progress. Handle midnight in local time. For Kung Fu Hustle, 1,214 / 5,966 s gives 20.35% and 4,752 s left.
- In `App::poll`, refresh visible matching playback on changed seconds. For idle estimates wake at the next displayed time boundary, accounting for remaining seconds, then cancel off Home or while hidden. Recompute on resume. After final progress persistence completes, refetch Home once, not before the POST returns. Preserve the selected button on same-ID refresh.

## Shelves and queue

1. In `state.rs`, replace numeric shelf arithmetic with `HomeShelf::{Hero, Continue, NextUp, Queue, Recent}` in that order. Build one ordered projection for rendering, `move_selection`, `selected_item_id`, `open_selected`, prefetch and scroll targets. Skip empty sections. Hero occupies one slot irrespective of action count. Preserve the card occurrence on reorder; if removed, clamp to its old column, then the nearest surviving section, or no selection. Keep the remembered card column independent from the hero action index.
2. Use `app.queue` everywhere. Seed from `HomePayload.queue` only until a live queue result arrives, including an authoritative empty result. Refresh via `FetchQueue` after reconnect and queue events. Coalesce overlapping reads or discard older generations. Reconcile Home and `queue_selected` together. Key queue cards by `entry.id`, never `item_id`; key other occurrences by surface, shelf and item ID with an occurrence suffix if needed. Namespace child action, plate and hover keys too.
3. In `runefin-core/src/models.rs`, add optional, defaulted `QueueEntry.item: Option<Box<MediaItem>>`, omitted when absent. In `runefind/src/db.rs::list_queue`, extend the existing left join with nullable `i.payload_json` at column 8. Hydrate collected rows with current offline data; populate `enqueue` too. Missing or malformed media must preserve the row, ID and position. Use a borrowed media record or a projection of entry ID **as occurrence**, `item_id` as media ID, title, subtitle, type and runtime. Never fetch details once per queued card. Check all struct literals, CLI serialization and old payloads.
4. In `views/home.rs`, replace the six text buttons with the shared wide card and a small ivory tabular ordinal (`01`) over a lower-left scrim. Use 28 pt content gutters, 20/26 serif semibold headers, an aligned quiet `view all →` link and 12 pt between header and rail. No false totals: only show a count for the complete queue. Use wide stills for Continue, Next Up and Queue; poster-first Recently Added with wide episode/video treatment. Keep mixed rows baseline-aligned with reserved caption space. Hide empty headers and avoid a second copy of the hero as a separate shelf.
5. Vertical moves must reveal both the section in `home-scroll` and the selected card in its horizontal scroller. Replace the single pending scroll slot with ordered requests, resolved against mounted keys after layout. Horizontal moves reveal just the card. Keep sufficient inset for the focus ring at both ends. A queue card's primary action plays its `item_id` without dequeuing, consistent with `Route::Queue`; other card bodies open Details. Never let a quick action also fire the body.

### View all must reach beyond the preview

`runefind/src/db.rs::home_payload` currently takes 16 Continue, 16 Next Up and 20 Recent. Queue links to `Route::Queue`. For the other three, add `Route::Shelf(HomeShelf)` and `GET /home/{shelf}?offset=0&limit=60` in `runefind/src/api.rs`. Allow only `continue-watching`, `next-up`, `recently-added`; reject unknown slugs. Extend the existing ordered DB queries with paging, stable ID tie-breaks and a bounded limit plus one lookahead row. Return `{items, next_offset}`; retain the existing preview limits. Never label a capped first page as the full collection.

In `client.rs`, round-trip shelf, offset and request generation with `FetchShelf` and its result. Ignore stale responses. Append in order, deduplicate by media ID, reset on catalog invalidation. In `views/library.rs`, parameterize `poster_grid` selection instead of checking the `lib` prefix; only subtract the peek pane on Library. Preserve selection and scroll on Shelf → Detail → Back → Shelf → Back → Home. Add the route to dispatch, navigation, footer and shortcut help. Make the header action reachable by Tab/Enter with an accessible name such as “View all next up”. On an old daemon or failed page, retain the preview and offer retry/back rather than showing a false empty result.

## Shared card anatomy

Keep `views/mod.rs::media_card` as the Home/similar adapter and `card_at_width` as the variable grid adapter. Extract `card_face` independent of activation. Pass a stable occurrence key and an explicit interaction policy (open, queue play, Library select/peek) instead of inferring all behavior from the key prefix. Update `views/detail.rs` poster, similar rail and episode-row uses of `plate`/`still` together; keep Library single-click selection and double-click detail. Check Person, Studio and SyncPlay grids as shared consumers.

| Layer, back to front | Implementation |
|---|---|
| Frame | 164 × 246 poster or 264 × 148.5 still at nominal width. For fluid widths use `h = w × 1.5` or `w × 9/16`. Reserve 8 pt gap + 17 pt title + 2 pt gap + 15 pt subtitle even when unknown. Keep captions outside the transformed layer. |
| Light | `plate_lift` below the clipped image, shallow resting shadow plus deeper soft and tight contact shadows crossfaded by group opacity. `specular_rim` uses an inset 0.5 pt spread with a brighter top edge, not a layout border. Keep the corners consistent with the existing plate. |
| Motion | Parent `hover_group` with `hover_motion(SNAPPY, SNAPPY)`, plate `group_scale(1.028)` for spring hover lift, replacing whole-card `hover_scale`. No scale or animated transition under reduced motion. Start with 24 pt vertical scroll inset and adjust external gaps; verify neither edge cuts the halo. |
| Selection | Outside the clip, 2 pt solid active theme accent (`#e5a95e` in Screening Room) plus 20 pt soft glow. Only one logical keyboard target glows. Hover alone gets lift and a neutral rim. Contrast must survive light artwork and light mode. |
| Status | One restrained top-right `4K · DV · Offline` chip, only include supported facts. Inspect video stream width ≥3840 **or** height ≥2160 (include 3840 × 1600); DV/DOVI overrides HDR/HLG. A matching live download job supersedes cached `offline_status`; only completed means Offline. No duplicate dot or empty chip. |
| Actions | Lower scrim on hover or selection, Play / Queue / Download at least 10 pt above progress. Keep the ordinal clear. Hidden controls must not receive taps. Mount active controls only on the relevant card or gate hit tests explicitly. Give each an item-specific accessible label. One card Tab stop, with Space, `q`, `d` equivalents and discoverable hints. Suppress parent single/double activation for child events. |
| Progress | Clip a crisp 3 pt bottom rail to the image. For positive finite duration and partial progress only, fill `w × clamp(position / duration, 0, 1)` in accent. Keep it visible under selection. |

Use one action eligibility check for pointer, hero, quick keys and menu. Resolve a playable next episode for container Play or direct to Details when none exists. Never queue/download a Series or Season ID. Avoid duplicate in-flight mutations; a completed download is a status, not another add. On queue occurrences suppress re-add and retain entry identity for removal. Do not make unavailable actions silently play.

### Copy by item, not by image shape

`card_copy(item)` returns full accessible title, visible title, subtitle and optional time. Join only populated fields with ` · `, truncate within reserved lines, expose full strings to assistive technology. Prioritize `12m left` over runtime for partially watched files. Keep text out of the artwork except the no-image fallback.

| Item | Title | Subtitle |
|---|---|---|
| Movie | Clean film name | Year · time |
| Episode | Series, falling back to episode | `S01E02 · episode name · time`; suppress repeated series prefix and generic “Episode 2” |
| Series / Season | Name | Year or parent series · known unwatched count; omit untrusted counts |
| YouTube video | Video name | Channel · publication date; never a season code |
| YouTube channel | Channel name | Channel metadata only, no fabricated episode or runtime |

Give YouTube precedence over Episode formatting. Add `display_episode_code()` for shared hero, detail, playback and card use. Tighten `theme.rs::clean_display_title` so ordinary punctuation and `eps1.0_hellofriend.mov` survive. Only split credible scene-release or dot-wrapped titles.

## Artwork ownership, failures and hover

`runefin-core/src/jellyfin.rs::parse_item` folds parent and own backdrop tags together. An episode with its own Primary can therefore request a series backdrop under the episode ID. Keep own fields own-only. Add optional `parent_backdrop_item_id`, `parent_backdrop_image_tag`, `parent_thumb_item_id`, `parent_thumb_image_tag` to `MediaItem`; parse `ParentBackdropItemId`, `ParentBackdropImageTags[0]`, `ParentThumbItemId`, `ParentThumbImageTag`. For legacy episode/season rows with an ambiguous backdrop and no parent ID, try series then self until resync. In `runefind/src/sync.rs::ensure_artwork`, never substitute a series tag under the child's ID.

Replace `card_art_spec`'s single choice with `MediaItem::art_candidates(ArtShape) -> Vec<ArtRef>` and one shared request plan `(candidates, width)` for prefetch, visible requests and painting. Each candidate includes owner, kind, tag and orientation. P/B/T mean own Primary/Backdrop/Thumb, pB/pT mean explicitly owned parent assets, S means `(series_id, Primary, series_primary_image_tag)`. Skip missing IDs/tags, deduplicate by owner and kind, and keep only real candidates.

| Slot | Ordered choices |
|---|---|
| Hero, detail backdrop, peek | B → pB → T → pT → P → S |
| Wide Episode or Video, including YouTube | P → T → B → pT → pB → S |
| Wide Movie, Series (including channels), Season | B → T → pB → pT → P → S |
| Episode poster | S → P → T → B → pT → pB |
| Other poster | P → S → T → B → pT → pB |

Use 320/480 for poster/still, 400 for detail poster, 800 for peek and 1280 for hero/detail backdrop as initial cache tiers. Prefer the best resident rendition while the target loads. Fill matched shapes; fit portrait fallbacks over a tonal field in wide slots. Preserve geometry even without any tags: draw a title/monogram plate in `still()` and the detail poster, a tinted gradient behind already-present hero or detail text, and a titled fallback in peek. Never paint an empty image box. Reuse the plan for Home, Library, Detail (including season switches), Person, Studio and room results.

- In `client.rs`, every artwork request must terminate with `ArtworkLoaded` or new `ArtworkFailed { cache_key, missing }`, including transport, status, decode and cancellation paths. `runefind/src/api.rs::get_artwork` must distinguish confirmed missing (404) from upstream failure (502). In `state.rs`, deduplicate in-flight work by asset and width; register each waiting occurrence's remaining chain. On either result clear in-flight. On failure advance **all** waiters directly, without waiting for another visibility transition. Expire confirmed misses at sync/tag change; retry transient errors on reconnect or bounded backoff. Drop departed waiters and ignore obsolete generations.
- Separate art from stream prewarming. Paint hover feedback immediately. After 180 ms continuously over the same occurrence or stationary keyboard focus, send one `Prewarm` for a playable ID. Cancel on leave, scroll away, new target or route change; a sweep or held arrow must not warm every title. Apply to `card_at_width` and `episode_row`. Resolve containers to an actual next episode or skip. Deduplicate active work in daemon `prewarm_item`, release on every exit, skip offline network fetches, and update `api_tests.rs::make_test_state` for new state. Never let hover move logical selection or change Library peek.

## First paint and freshness

Follow `~/Programming/tetrastack/perf.md`: cache first, reserve real dimensions, no visible skeleton for fast loads. A configured Jellyfin client does not prove reachability. Separate the app → daemon link, daemon → Jellyfin sync outcome and whether the displayed catalog has content.

1. In `runefind`, serialize sync attempts under a daemon-owned gate. Publish defaultable sync status (running, last result, sanitized error category) and `server_now_ms` alongside `HomePayload.last_sync_epoch_ms`. Do not expose raw upstream errors or infer a network outage from an auth/DB failure. Only a successful sync advances the timestamp. Publish final status before `sync.updated`; disconnecting a sync caller cannot strand `running`. Ensure a competing daemon fails its listener bind before touching the active socket or starting another sync. Catalog deletion/pruning is a separate migration, never a side effect of showing freshness.
2. In `client.rs`, surface `HomeFailed`, link transitions and sync events instead of silently dropping failed reads. On event-stream reconnect, subscribe first and refresh Home, queue and downloads once, coalescing existing setup requests. Track request generations across connections; reject obsolete results before both display and disk writes. Keep the last useful data on transient failure. A successful authoritative empty response can replace cached content.
3. Persist a bounded versioned snapshot after `App::accept_home`, using a private same-directory temporary file and atomic rename. Scope data and artwork to the active server and account, never include credentials, invalidate on account change, and skip restoring if identity cannot be verified. Restore before first view within a measured startup budget; ignore corrupt or incompatible snapshots. Read local art on a worker before HTTP where cache identity matches. Retain text or the prior decoded rendition until the replacement has actual dimensions; a failed decode must advance the same failure chain.
4. Share `hero_frame`, `shelf_frame` and `card_frame` between placeholders and content. Reserve 440 pt hero, register, gutters and exact card caption slots from frame zero. Reuse previous shelf shapes/counts when known, otherwise one wide and one poster shelf. Keep placeholders noninteractive and invisible for 200 ms, then reveal static tonal plates with a keyed wake. No spinner or forced transition on a cache hit. Matching shapes must have identical bounds; first-ever unknown shelf count can change document length.

| First matching state | Home behavior |
|---|---|
| Any usable content, including queue only | Keep it visible and navigable during refresh or disconnect. Show status inline. Only offer playback when the required path is available. |
| No content, daemon unreachable for ≥1 s | “runefind unavailable”, reconnect automatically and offer retry. Do not claim Jellyfin is down. |
| No successful response yet | Reserved warming frame. A failed HTTP read with a live link shows retry, never endless connecting. |
| No successful sync, setup absent or sync failed | Show setup or a short failure reason and the appropriate settings/retry action. |
| First sync running | “building your catalog…” in the reserved frame. |
| Successful sync, no titles | “nothing here yet”, guidance and `sync now`. No phantom hero target. |

Replace `sidebar_head`'s unconditional direct claim. For a valid sync timestamp compute age at receipt as `max(0, server_now_ms − last_sync_epoch_ms)`, advance locally, and persist the corresponding local sync instant, not the fetch time. Zero means `never synced`; missing server clock requires a trustworthy local clock or an unknown label. Use `synced 4s ago`, `sync failed · last synced 3m ago`, or `daemon offline · last synced 3m ago` with compact variants and full accessible text. Update a fixed-width text slot only at the next second/minute/hour/day boundary, suspend wakes offscreen and recompute after resume. No frame loop. A refresh, cache read or queue event never resets the age.

## Build order and proof

Land the focus fix and its regression test independently first. Then implement shared copy, artwork ownership and failure handling, card/hero visuals, live queue and full shelves, then the snapshot and sync lifecycle. Keep daemon changes backward-readable. Run `./check` (format, workspace Clippy with warnings denied, workspace tests) after integration.

| Test boundary | Required evidence |
|---|---|
| `main.rs::tests`, using `overlays.rs`'s channel-backed `DaemonBridge` fixture | Inject a Movie with ID `kung-fu-hustle`, position 1214, runtime 5966. Drive actual `on_key` with `l`, then Enter. Assert button 1, route `Detail("kung-fu-hustle")`, exactly one detail fetch and **no** `DecideTracksAndPlay`, queue or download. Repeat with Right. Check both wrap directions, all four dispatches, held Enter, episode target IDs and no hero. |
| Headless input, actual focused controls | Tab to Details → Enter opens Details; Tab to Details → `l` → Enter sends one QueueAdd. Shift-Tab, click, Space, `q`, `d`, `g h`, modal and typing cases. Verify single highlight, stable bounds, same-ID refresh mid-input, changed hero, stale clicks, shelf transitions and restoration. |
| Card and queue | Duplicate queue entries keep independent keys, progress and removal IDs. Old/absent payloads still render. Empty selected shelf clamps. Last card remains visible after vertical navigation. More than 20 Recent entries are reachable. Verify Shelf → Detail → Back twice, failed page retry and stale responses. Quick actions never open parent; hidden actions cannot intercept taps. |
| Art and metadata | Enumerate all 64 masks of P/B/T/pB/pT/S across shapes and item types, including missing owner IDs. Assert ordering, deduplication and fallback. Test legacy parent ownership, 404 and 502, decode failure, multiple waiters, no-tag plates, YouTube dates, scoped UHD, DV over HDR, offline precedence and reduced motion. Sweep cards faster than dwell: no stream requests. |
| Startup and time | Fake clock at 199/200 ms and 3 s delayed responses. Compare placeholder/content rectangles. Cover cache miss, wrong account, stale generation, empty success, daemon restart, upstream failure, SSE gap, concurrent sync, midnight, suspend and unknown runtime. Verify no idle rebuild loop and no false freshness. |
| Visual review | Capture 1360 × 860 and 760 × 520, dark/light, 1×/2×, with real and absent artwork, two-line titles and all four focus states. Check clipping, contrast, caption stability and first/last halo clearance. Profile a full grid before increasing mounted quick-action count. |

Stage 1 does not change the app. Integrated keyboard behavior, rendering and lifecycle tests remain unproven until implementation and verification in the target tree.
