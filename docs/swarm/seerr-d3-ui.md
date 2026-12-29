# SD3 · Discover & Requests

Stage 1 design against `dfa8064`. Paths below are relative to `crates/runefin-app/src`. This is a plan, not a rendered or shipped interface. Dimensions are logical points.

**The screening journey:** `g r` → `/` → type a title → Down to the first result → `v` to inspect it → choose a related series → request only missing seasons in SD4's sheet → `]` to follow progress. Return to the exact print with `[`. A local film goes straight to Detail or playback. No hero competing with the first shelf, no nested dashboard, no second command palette.

## One route, two retained workspaces

Add `Route::Discover` and `App.discover`. Put the two tab bodies in `views/discover.rs` and `views/requests.rs`; shell, state, bridge and shared view edits belong to the integration owner. Names below describe proposed application state, not new Rune APIs.

| State | Invariant |
|---|---|
| `tab: Discover / Requests` | Change in place, no history push. Remember a scroll anchor and selected identity for each tab. Restore on return from Detail, playback or the sheet. |
| `search`, `kind: All / Movies / Shows`, `missing_only` | Separate editor from Library and Ctrl+K. Keep original text for display, trimmed text for dispatch. A whitespace-only query immediately restores shelves. |
| `shelf`, `selection_by_shelf`, `grid_selection` | A selection is `(section, entity)`, never an index alone. Remote entity = `(movie or tv, TMDB id)`; local entity = Jellyfin ID. Reconcile by identity after every projection, then nearest surviving position, then first, else none. |
| `peek_open`, `subject_trail`, `action`, `similar_selection` | Root follows the highlighted card. Related titles push within Peek, preserving the root cursor. Moving to another root clears the trail. Store action by meaning, not a fixed 2×2 index. |
| `request_filter`, `selected_request_id`, `confirm_by_id`, `busy_by_id` | One row per request ID, even for identical titles. Confirmation never moves with a sort or recycled position. |
| `focus` | Exactly one of toolbar, editor, results, Peek actions, Similar, request rows or row controls. A modal supersedes these and remembers its invoker. |
| `loads[slot]` | Independent discover, local search, remote search, detail and requests slots. Each has entity/query, generation and idle/loading/ready/error; refresh may retain the **same** entity's last success. |

Use the existing off-thread bridge. On replacement, retry, account change or exit, invalidate superseded reads. Match slot + identity + generation on both errors and successes, including A → B → A. A late mutation still reconciles server state even after leaving the route. Never write workspace results into `App.search_seerr`, `App.detail` or Library's Peek. The palette's two-phase search (`client.rs:609–630`) is a timing precedent, but its silent remote failure is unsuitable here. Explicitly deliver remote errors.

Use SD1's flat DTOs through SD2. Trust `jellyfin_media_id` only after daemon validation. A TMDB number, title/year guess or Seerr availability flag is never a playback ID. Bind actions to the displayed entity and revalidate at activation. Request creation always opens SD4's shared `Dialog::SeerrRequest`; no direct POST, assumed profile, optimistic status or API key in the view.

## Shell and input

Insert `nav-discover` first under **Screening**, after the last library and before Queue (`main.rs:691–785`). Use a local 24-unit compass `Icon` like `PLAY` in `views/mod.rs:37–41` (circle centered at 12,12 with radius 9; needle from 16,8 to 8,16 in currentColor). Keep the magnifier for Commands. Both tabs select this entry. Reuse `count_trailing` for the known active count, omit unknown/zero and compact counts. At `<840` keep Discover in scrolling `nav-places`, never in the fixed SyncPlay/Admin/Commands/Settings cluster. Preserve the 2 gap, 24 fade/margin and one `nav-rail`; reveal the selected item on chord navigation. Long library lists must scroll independently of the four tools.

`g r` selects Discover. Add `R Discover` to `ChordBar`, command navigation and shortcut help. Keep plain `r` and Player brackets untouched. Route `[` to Discover and `]` to Requests through the same tab setter as pointer selection. Suppress repeats except movement. Preserve `main.rs:98–201` precedence: sheet/palette, text composition, chord, contextual Back, then route keys. Inside text, brackets and letters are literal. `/` cancels a chord, switches from Requests if necessary, leaves Peek focus and focuses the mounted search field. Down or Enter commits text and moves to results without activating the first card. Escape handles one layer per press: sheet/confirmation or other overlay/chord → active editor or applied search filter → Peek (pop Similar first, then release focus and dismiss takeover) → Back. Clear only the current tab's filters. Do not dispatch a focused control and a window shortcut for one key.

At 760 keep the single-line chord legend to H, R, Q, D, A and comma; other suffixes still work and appear in `?`. Compact footer: `/ search`, `V peek`, `[ ] tabs`, `Enter` plus the actual action, `? all keys`. Requests substitutes movement and inspection for search/Peek hints. Keep the existing 32-high footer, never duplicate `?`.

### Header

Inside the sheet use a 48-high first row with 28 side insets, `serif(24,600,30)` “screening room”, flexible space, then **Discover** and **Requests (N)**. N counts unfiltered loaded requests, not active requests. Omit the suffix before a successful read. Use the `TabBar`/`TabItem` and `on_pick` composition in `views/admin.rs:24–75` with a formatted label for parentheses. For an explicitly gliding underline if needed, replace the strip with two focusable labelled row buttons and **one** 2-high accent rule on the selected child. Move that rule via the `matched` → `matched_in_place` → `matched_motion(motion::SNAPPY)` pattern from `views/mod.rs:267–289`, omitting the chain under reduced motion. Do not stack two indicators or assume a tab animation option.

Below, one full-sheet controls row, 28 side insets, 10 gaps, 8 vertical padding, wrapping at natural widths; then `divider_keyed`. Only the body splits for Peek. At short heights omit the redundant “screening room” title and reduce the tab row to 38. Use `grow(1).min_h(0)` for the body, not window-height children.

Use `arrows` / `h j k l` for spatial motion. Single press selects a poster; double press and Enter route to local Detail, the eligible Request sheet, or inspection for unresolved/active media. Space plays a resolved local target or opens the eligible sheet, never submits. `v` opens and focuses Peek or closes it; `h` at the leading dock action returns to the grid with Peek still visible. Tab reaches controls in reading order. Restore focus by key, not index, after an overlay. Only the focus owner gets a bright ring: `luminous_ring` for the print, `action_focus` for the current button, `quiet_locator` (1 pt) on a retained print when focus leaves it. Suppress the duplicate native outline for the custom-ring owner as in `views/mod.rs:225–289`.

## Discover · one search field, two projections

Use Library's `SearchBar::new` pattern (`views/library.rs:78–125`) with key `disc-search`, `/` hint and placeholder “Search movies and shows…”. Width 360 on a wide sheet, 240 below 900 sheet width. Follow with `Segmented` All / Movies / Shows and independent `ghost_action` Missing only (selected fill `accent × .17`). Put a quiet `Peek V` toggle beside the tabs when compact rather than squeezing the editor. Keep controls outside the split. Filter both shelves and results immediately. All includes films and series; omit people, episodes and invalid IDs. Missing only excludes verified local and fully available titles; keep missing titles in flight with their status and suppress duplicate requests. It is a library filter, not an authorization check.

### Empty query

`SeerrDiscoverPayload` → **Trending Now** (`trending`), **Popular Movies** (`movies`), **Popular Series** (`tv`), **Upcoming** (alternate `upcoming_movies` and `upcoming_tv` in source order, append remainder). Deduplicate typed IDs inside each shelf only. Skip filtered-out shelves for navigation. Never reuse Home's numeric queue index. Pending loads reserve card geometry using plain stock like `home::waiting`. Failed loads show a labeled Retry, not a fabricated empty feed. Show a centered Clear filters state only after a successful projection with no matches.

* Copy `views/home.rs:550–577`: 16 section gap, 30 header with `serif(20,600,26)`, horizontal scroll with wheel, 36 edge fade, 28 margin, inner `px 28, pt 16, pb 12`, 16 card gap. Default art 164 × 246. At window heights below 620 use 132 × 198. Captions below the art: 8 gap, one 17-high `sans(13,550,17)` title, 2 gap and one 15-high `num(11.5,450,15)` year/type, intentional ellipsis and full spoken label. Reserve both lines. Compact shelf height = 298; regular = 346.
* Reuse `plate` from `views/mod.rs:293–319` for the **unclipped** `shadow_carrier`, radius 8. Inside it, selected ring or locator, then a sized frame containing `clipped_content(8, art)` and finally `specular_rim(8, p.hair).inert()` (`theme.rs:249–278,317–323`). The current `still` uses a flat bezel; substitute the rim here, do not draw both. Clip only the raster and badge, never the shadow or ring. Keep 1.028 hover lift and SNAPPY unless reduced motion. Missing art uses card stock and a wrapped serif title. Request images on visibility, deduplicate in flight and never prewarm a remote playback stream.
* `h/l` clamp, `j/k` skip empty shelves and restore that shelf's last cursor. Reveal the whole selected section vertically when possible and the print horizontally. Adapt `home.rs:699–714` to `reveal_shelf_card`: read `tx.read_scroll_offset` for that strip; `hi = index × (card_w + 16)`, `lo = hi + card_w + 56 − viewport`, `x = clamp(min(max(offset, lo), hi), 0, max_scroll)`. Call `tx.scroll_to_with(key, x, 0., motion::SNAPPY)`; column 0 always lands at offset **0**, leaving **28** from the viewport edge. Wait for mounted geometry after resize or Back. Retarget on repeat, no per-key animation queue or polling timer. Reduced motion uses the same target with `Spring::NONE`. Target 120 Hz (8.33 ms/frame), not a measured guarantee.

### Nonblank query

Publish local archive results immediately; coalesce remote typing for 150 ms and flush on commit. Clear the old generation on every edit, including clearing to shelves. Show a **Local Archive** section if present, then **Seerr · TMDB**. Keep local matches visible on remote failure and put Retry only under the affected heading. Do not display “No titles found” until both sources succeed. Use the verified Jellyfin ID to merge duplicate remote metadata into a local hit, retaining its local key and remote dossier; never merge a remake by name. A local-only result can open/play using local facts without a TMDB detail fetch.

Use `compute_lib_cols(false)` and `views/library.rs:703–728` for both column stepping and display. Today `peek_visible()` is Library-only. Introduce a shared route-aware **reserved width** in the column calculation and rendering; do not make Library's Peek active on Discover. `inner = sheet_width(s,p) − reserved − 48`, `cols = clamp(floor(inner / 176), 2, 7)`, `w = floor((inner − 12 × (cols − 1)) / cols)`, `h = 1.5w`. Section side padding 24, column gap 12, row gap 22. Both grids start on fresh rows. Build movement from visible row slices; clamp the column on short rows, traverse section boundaries vertically, no sideways wrap. Right edge may enter the dock. A late source cannot steal selection: preserve the same identity or its merged local equivalent. Reveal the selected row after layout. When a card is taller than the viewport align its top, leaving normal vertical scrolling available.

## The dossier

Dock only on Discover with a valid subject, `win_w >= 1040` and room for two columns. Otherwise replace the body beneath the tab strip with a focused dossier and visible Back control; retain the unmounted grid's anchor. No translucent click-through overlay. At narrow widths center the same sheet on the available stock. `/` exits takeover before focusing the editor. Crossing a breakpoint preserves subject and action.

* Mirror `views/library.rs:509–588`: 356 outer width including 10 right inset, 10 top/bottom, 346 inner `raised_sheet`. Key the scrolling dossier by subject, fade 16/20, put the divider and pinned actions **outside** it. Content `px 18, pt 4, pb 20, gap 14` leaves 310 for copy. Controls `px 18, py 14, gap 8`, 34 high; a second row is 42 more. Use unequal widths or stack long actions instead of clipping them.
* Center a true 16:9 still, **263.11 × 148**, within a 346 × 148 band. Full-width cover would crop the frame. Use `cover_art` with `Align::Start` and the Peek mask from `views/mod.rs:125–188` over picture and glow together: `(0,.94), (.28,.86), (.52,.58), (.74,.24), (.90,.05), (1,0)`. With no backdrop, center an 88 × 132 poster on tinted stock. If both paths are absent omit the band; never stretch a poster or flash the previous title.
* Use proxy art only: w185 miniatures, w342 posters, w500 or w780 stills. Extract a validated basename from legacy metadata, never fetch its URL. Cache by media type, TMDB ID, role, filename and size. Extract Oklab tint off-thread alongside decode (`ambient.rs:16–35`, `client.rs:967`); prefer backdrop, then poster. Use `ambient_glow_layer(tint, p.dark())`, not a new wash. Preserve `ambient::tone`, 0.18/0.10 peak opacity, stable glow identity and `Spring::NONE` under reduced motion. Text sits below the feather on solid stock.
* Render the original title in `serif(22,600,27)` with wrapping. No filename cleanup on TMDB titles. Follow with `num(12.5,500,17)` facts, e.g. `2024 · TMDB ★ 7.9 · 1h 52m` or `3 seasons` (positive numbered seasons), and a wrapping status pill. Omit absent facts and their separators. Genres wrap with 6 gaps. Use `home::synopsis(raw, 220)` before wrapping at `sans(13,420,20)`; let the scroll absorb long text. Compact Director and Cast lines show supplied directors and the first four actors, no invented local person links.
* **Similar titles** ends the scroll: up to eight distinct 66 × 99 mini-posters, 10 gap, horizontal wheel, 12 edge fade, 8 vertical clearance. Four fit in 310. Exclude self. Label each by title/year; press or Enter replaces the dossier subject, not the underlying selection. Left/right reveal cards. Back restores the previous subject and miniature. Omit an empty row. A failed detail load keeps the selected card's own basic metadata and offers Retry.

Resolve footer actions from one ordered list shared by render, focus and dispatch:

| Evidence | Actions |
|---|---|
| Verified local match | **Open in Library** → `Route::Detail(id)`; **Play** only for a concrete playable film/episode. Resolve series through local detail, never play the container. |
| Partial local TV | Keep local actions. Add full-width **Request more seasons** only for missing regular seasons not already covered; let SD4 validate the selection. Show active coverage separately. |
| Missing, requestable, no active coverage | **Request Movie** / **Request Show…** → shared sheet. Partial TV without local ID can request uncovered seasons, never play. |
| Pending or processing | `Requested · Pending` / `Requested · Processing` and **View in Requests**. Select by request ID, otherwise matching typed media; if absent from the loaded page, refresh and say so. Never silently highlight a different title. |
| Available without local ID | `Available · Not linked locally`. Offer Refresh, no false Play or duplicate request. |
| Unknown connection, permission or coverage | Keep verified local actions. Explain missing evidence; retry or inspect before enabling mutation. |

## Requests · follow a title from approval to the archive

Use the second header row for `Segmented::new(...).fit().on_pick(...)` with **All / Active / Available / Mine**, a flexible gap, quiet `num(12,500,16)` summary and `ghost_action` **Refresh**. Keep counts unfiltered. `61 requests · 2 active` is valid for a complete set; if limited, say `40 loaded · 2 active` and scope filters to loaded rows. Never infer a global total from page length. Distinguish partial counts in the navigation label too. Unknown count is not zero.

**Projection.** Preserve newest-first server order. Active = request 1 or 2 with media not fully available. Available = media 5; request 5 alone means Completed, not proof of availability. Mine compares non-null `requested_by_id` with the linked `seerr_user_id`. Without a link explain why Mine cannot be determined; no username matching. Request codes 1/2/3/4/5 mean Pending approval / Approved / Declined / Failed / Completed. Media codes 1/2/3/4/5 mean Unknown / Pending / Processing / Partial / Available. Keep both facts: for a declined request on an independently available film, show Declined on the row and the verified local action. For partial series name the requested seasons; never treat a series-level status as per-season evidence.

**Layout.** Adapt the rhythm of `views/queue_downloads.rs` using only `views/admin.rs:151–162,487–538,599–629` and `views/syncplay.rs:186–213` primitives. Scroll the list under its own stable key, 28 horizontal and 16 vertical insets, 4 between rows. For each row:

1. `py 11`, 10 inset on either side, 12 gaps, 6 radius, quiet hover `ink × .055`, selection `accent × .09`. A 48 × 72 w185 poster establishes a 94 minimum height. On failure use a neutral plate, not a broken image.
2. Flexible `grow(1).min_w(0)` copy: serif 18/23 title, year and `Movie` or `TV · S1, S2` at 12/16, then a neutral requester chip and relative timestamp (`tetraslam · 2d ago`). Join known values only. Deduplicate and sort season numbers, compress consecutive runs, allow wrapping. Use Home's age-label pattern; omit invalid timestamps. Long names wrap anywhere, rows grow.
3. Reserve 136 for the status and 152 for right-aligned controls. At 900 the inner 648 leaves `648 − 20 − 48 − 136 − 152 − 36 = 256` for copy. Below 640 inner, put status and actions on a wrapping second line. Keep both confirmation labels within the same action slot. No title underneath an action.
4. Only with a finite **reported** `download_progress` in 0…100 on active media, render the percentage and a 3-high amber meter (`w_frac(percent / 100)`, 1.5 radius). Zero is valid. Without a value, omit the meter entirely. Never derive progress from elapsed time, episode count or approval. No progress rewrite of terminal states.
5. **Open / Play** require a verified local match and, for Play, a playable target. Pending and removable → `ConfirmButton::new` with per-row `ConfirmState`, `confirm_label("Cancel request?")`, `danger_at_rest(true)` and `on_confirm` following Admin. Recheck current account, request ID, subject, owner, request 1, `can_remove`, freshness and no in-flight deletion **again** on confirmation. First press sends nothing. Second reserves the ID before sending once; server reauthorizes. Tick like Admin in `App::poll`; disarm on focus loss, Escape, tab/filter change, removal or status/owner change. Never inherit an armed state after reordering. Keep the row until success. On conflict refetch; on failure show safe copy and require a fresh confirmation.

`j/k` moves by request ID, `h/l` selects an enabled action. Enter on the row inspects the typed subject, Space uses the media resolver, neither implicitly cancels. Enter on an explicit control acts once. Keep the selected row visible after filter changes or refresh. Refresh on entry, manual Retry/Refresh and `seerr.updated`; while Requests is visible with active rows, coalesce a foreground refresh every 30 seconds to catch external changes. Stop on exit, avoid overlapping reads, back off after errors. A successful mutation invalidates affected detail, request rows, shelf and search statuses. Preserve the query and scroll.

| Read state | Body |
|---|---|
| No reply | Center `Loading requests…`, no zero or empty claim. |
| Successful empty | Center `EmptyState` in the **remaining body**: “No requests yet” with Browse Discover, or “No matching requests” with Clear filter. For a limited page say “No matches in loaded requests”. |
| First failure | `floating_sheet` error row, 16 × 8 padding, 12 gap, wrapping sanitized explanation “Could not load requests” and 34-high **Retry**. No empty state. Distinguish unconfigured, unlinked and unreachable. |
| Refresh failed | Keep only same-account data, show stale banner “Could not refresh requests” + Retry, suspend destructive controls. Clear banner only on a current success. |

## Breakpoint ledger

Default open sidebar. `sheet = win_w − sidebar − 16` (`views/mod.rs:113–120`). The stepped values in `main.rs:657–667` are sheet **origins**, not sidebar widths. Reserve 356 only for an actually docked subject. Require `sheet ≥ 356 + 48 + 2 × 176 = 756` in addition to the window threshold; a dragged sidebar can force takeover. Use the live width when hidden or dragged.

| Window | Sidebar | Sheet | Header/list inner | Search columns × slot width | With Peek |
|---|---:|---:|---:|---:|---|
| 1440 × 900 | 224 | 1200 | 1144 | 6 × 182 | 4 × 190, dock |
| 1040 × 700 | 202 | 822 | 766 | 4 × 184 | 2 × 203, dock |
| 900 × 700 | 180 | 704 | 648 | 3 × 210 | takeover |
| 760 × 520 | 0 | 744 | 688 | 3 × 224 | takeover |

At 760 the page has `520 − 49 − (p.m.row_h_compact + 8)` height before its header (`views/home.rs:215–222`). With a 28-high rail and 38 + 46 + 1 header budget, 350 remain. Cap short-window grid art at 168 × 252 centered in the computed slots; this keeps a 294-high print plus caption visible between two 22 margins. If toolbar wrapping consumes another line, shrink art to `floor((body_height − 44 − 42) / 1.5)` wide or allow the toolbar to scroll with the body. Never squeeze the aspect ratio. At 1040 docked, two 164-wide shelf prints plus gap and gutters use 400 of 466. No extra edge padding on the scroll viewport.

**Key ledger.** Use `disc:{section}:{kind}:{id}:{part}` for shelf/grid controls, `disc:local:{jellyfin_id}:{part}` for local cards, `disc:peek:{subject}:{part}` for dossier and `disc:similar:{parent}:{kind}:{id}` for its children. Include section in row, divider, focus target and strip IDs. `req:{request_id}:{part}` for list children; include subject/status in confirmation identity. Never key by title or reuse Library/Home keys. Deduplicate within each source. Mount exactly one matched underline and one active action ring, never one per row. Rebuild focus targets after filtering or breakpoint changes.

## Status ink and verification

One top-right mark at most, inset 8 on both axes, `h 18, px 6, radius 5`, `num(10.5,600,14)` as in `views/mod.rs:364–376`. Use opaque stock under colored text using `Color::srgb`, not translucent type over arbitrary artwork. No saturated slab, checkmark ribbon, second badge or sticker on miniatures. Include meaning in the accessible label. Prioritize Partial over In Library for incomplete TV; Downloading only with actual progress, otherwise Processing. A missing unrequested title needs no mark. Use these same pairs on dossier and request pills.

| Meaning | Screening Room ink on `#222226` | Cinema Paper ink on `#F4F1EA` |
|---|---|---|
| In Library, Available | `#82D9AE` 9.42:1 | `#18644A` 6.29:1 |
| Pending, Approved, Completed, Unknown | `#9E9A91` 5.65:1 | `#5A554D` 6.55:1 |
| Processing, Downloading, Partial | `#E5A95E` 7.68:1 | `#9F4D18` 5.25:1 |
| Declined, Failed | `#FFACA0` 8.80:1 | `#953728` 6.52:1 |

Computed for these solid sRGB pairs with linearized relative luminance `L = .2126R + .7152G + .0722B`, ratio `(lighter + .05)/(darker + .05)`. All exceed 4.5:1. Preserve opaque backgrounds on hover, selection and disabled/stale rows. The calculation does not certify arbitrary theme tones or a rendered frame.

### Stage 2 evidence required

1. At each ledger size in both themes capture the shell, chord legend, shelves, query, dock/takeover and Requests with a long title, long requester, mixed-script synopsis, missing still and armed Cancel. Inspect actual bounds and keys, pointer targets and shadows. Confirm one bright focus mark, no obscured footer or clipped control, and tab/back restoration after resize.
2. Hold right, return to column zero, assert the 28 gutter after settling. Change shelf, reopen Peek, follow Similar twice and back out. Check reduced motion separately. Profile frame times during warm scrolling and cold artwork arrival on a 120 Hz display; record misses rather than inferring performance from the motion preset.
3. Exercise reordered A → B → A replies, equal movie/TV numeric IDs, a duplicate across shelves, local-only success with remote failure, and two requests for one show. Verify identity and no stale action. Check zero vs absent progress, identity-unlinked Mine, disconnected vs empty, stale refresh → Retry → recovery.
4. Arm Cancel then reorder, change status, leave the tab or revoke permission. Assert zero unintended deletes, one authorized delete after two explicit presses, one POST only after sheet submission, and refresh without focus theft. Check keyboard activation under PiP and modal/editor isolation.

Stage 1 verified source patterns, layout arithmetic and badge contrast only. Runtime bounds, focus behavior, animation and frame pacing remain unproven until the benchmark restriction lifts.
