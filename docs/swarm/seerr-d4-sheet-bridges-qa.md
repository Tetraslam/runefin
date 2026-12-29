# SD4 · Seerr request sheet, discovery bridges and acceptance gates

Stage 1 design only. No builds, tests, renders or live writes. Runtime behavior and fit are **unproven**. Use the pinned Rune workspace.

## One request boundary

All entry points call `open_seerr_request(media_type, tmdb_id, opener)`. Opening, highlighting and playing never POST. Only explicit confirmation in `Dialog::SeerrRequest { media_type, tmdb_id }` submits. Replace the two-field dispatch in `runefin-app/src/client.rs` and `runefind/src/api.rs::post_seerr_request` together: `runefin-core/src/ecosystem.rs::seerr_request` currently turns every TV request into `"all"`. Test the actual upstream body, not just the dialog state. Update the CLI consumer in lockstep; never silently broaden an empty selection to all seasons.

| Owner | Contract |
|---|---|
| App | Identity `K = (movie or tv, positive TMDB ID)`. Keep a draft outside the dialog enum: K, open generation, opener route/occurrence/action, detail and profile load states, chosen profile, selected season numbers, focus, `submitting: bool`, safe inline error. Fetch detail and profiles concurrently. Reject stale responses, including errors and A→B→A. |
| Daemon | Resolve the signed-in Jellyfin user to the Seerr user, validate service/profile membership and derive the root folder. Reject ambiguous identity or invalid input before forwarding. Credentials and service configuration stay here. Coalesce concurrent writes for the same account and K; conflicting payloads must reconcile, never inherit another payload’s success. |
| Wire | `POST /seerr/request` carries `media_type`, `tmdb_id`, `profile_id`, service identity if required, and **only for TV** a nonempty sorted unique array of positive `seasons`. Map to `mediaType`, `mediaId`, `userId`, `serverId`, `profileId`, `rootFolder` and explicit season numbers upstream. Do not infer `is4k` from a profile name. |

Before dispatch, recheck current K, loaded data, enabled profile, eligible selection and no pending attempt. Set `submitting` and reserve `(K, attempt)` synchronously before enqueueing; freeze edits and show “Requesting…”. Click and Enter share this path. Ignore key repeat, including the Enter that opened the sheet. Esc dismisses without implying cancellation. Keep the reservation outside the sheet through close/reopen; only the matching completion releases it. Never close a newer sheet or steal its focus.

* Accepted: toast “Request submitted” once, dismiss the matching sheet, restore focus, invalidate K everywhere (including palette and Peek), refresh detail and Requests, and refresh affected visible lists. Do not claim a download started. Guard against older reads overwriting the new state.
* Conflict (409) or no-op: refresh authoritative status, report “Already requested” only when confirmed, and intersect the old selection with remaining eligible seasons. No retry loop. Timeout after possible delivery: show “Checking request status…”, reconcile before enabling a deliberate retry. If unresolved, offer status retry, not another blind POST.
* Definite failure: release guard, preserve draft and focus, show a sanitized inline reason and retry where appropriate. If dismissed, surface the result via toast. A successful write followed by a failed refresh permits **refresh only**. No exactly-once guarantee across daemon restarts.

`SeerrRequestSummary` is the receipt. `seerr.updated {action, request_id}` is an invalidation hint: coalesce it with local refreshes, tolerate loss/reordering, never use it as a second receipt. The daemon’s omitted-TV-seasons compatibility path means all missing regular seasons; the sheet never uses it.

## Sheet geometry and focus

Extend `state.rs::Dialog`, `overlays.rs` dispatch and `close_dialog`. Use `mount_sheet` once: `floating_sheet` already wraps `shadow_carrier`; `runefin-dialog-clip` is its shrinkable, rounded `clipped_content` equivalent, inside the hairline. Keep shadow outside the clip. The growing `theme::clipped_content` helper belongs only on a bounded surface such as the poster.

Center a 560 px wide dialog, 24 px outer margin. At 760×520 the height cap is 472; at 1440×900 cap at 640. Movie shrinks to content. Compact TV budget, inclusive of spacing:

* 104 px header: 48×72 poster or placeholder, two-line serif title, year · Movie/TV · TMDB score when known. Label the dialog with the full title.
* 64 px Quality profile selector; 40 px Seasons toolbar with selected count and one bulk toggle. Long profile lists use a keyboard-selectable menu.
* 144 px for three 48 px rows at compact size, six rows at desktop; flex this viewport before shrinking controls. Scroll internally, reveal the focused row, keep a 48 px inline message slot and 64 px footer with Cancel and Request outside. Account for rim in remaining space.

Trap Tab/Shift+Tab: profile → bulk toggle → season list → Retry if present → Cancel → Request. Start on profile; Left/Right selects, Up/Down or j/k moves through rows, Space toggles an eligible row or named control. Locked rows remain readable with state labels. Enter submits once unless a menu or explicit secondary button owns it. Esc closes the menu first, otherwise dismisses via `close_dialog`. Use stable `seerr-season-{n}` keys, pass the mounted opener to `focus_return`, and invalidate draft reads on dismissal without clearing an in-flight write. Extend `sheets_keep_their_height_and_fit_the_smallest_window` and opener-return tests.

## Data behind the controls

`GET /seerr/detail/{media_type}/{tmdb_id}` supplies flat `SeerrDetail`; reuse current embedded profiles or fetch `GET /seerr/profiles/{movie|tv}` on cache miss or retry. Deduplicate overlapping reads. Bind each `SeerrProfileOption` by `(server_id, profile_id)` for Radarr (movie) or Sonarr (TV). Select `is_default` initially (observed Standard 8); Cinema (observed 9) is an explicit quality choice for 4K/remux where configured. Render real names, never hardcode IDs or promise a format. Ambiguous defaults require a choice. A stale removed option requires reselection. No valid options or failed detail = disabled submit with Retry, never guessed defaults. Movie omits the season section, and already available or active movies cannot submit.

TV: sort `detail.seasons` by `season_number`, one row per number ≥1. Join `detail.requests[].seasons` by number, never index or show-wide availability. Render “Season N · X eps · Year” from `episode_count` and `air_date`, omitting unknown metadata. Keep status text alongside color. Apply in order:

| Evidence | Row |
|---|---|
| Season media 5 | Available, emerald, checked and locked |
| Season media 3 or active approved request (request 2) covering N | Processing, amber, locked |
| Season media 2 or pending approval (request 1) covering N | Pending, amber, locked |
| Season media 4 | Partially available, locked pending explicit eligibility; do not assume all episodes missing |
| Missing media record or media 1, no active coverage | Not requested, selectable; declined/failed history alone does not block |
| Contradictory completion, unknown code or ambiguous active coverage | Status unavailable, locked, offer refresh |

Default `selected = eligible` **once** on first successful load. Subsequent refreshes intersect; never reselect cleared rows. “Select all missing” selects exactly eligible, becomes “Clear” when all selected. Available checks never count. At zero selection disable “Request N seasons” and prompt “Select a season”. If none eligible because all covered, say “All seasons already in library or requested”; distinguish no regular seasons, uncertain status and load failure.

## Cross-app bridges

| Seam (`runefin-app/src`) | Required behavior |
|---|---|
| `commands.rs::items/run`, `client.rs::Search`, `state.rs::poll` | Keep Ctrl+K local-first; debounce remote reads, tag both batches by palette session + revision + query, preserve the highlighted action ID. Remote failure must not erase local hits. Revalidate the selected K against current rows, close palette before mounting the sheet, and restore the pre-palette origin on dismissal. Replace `requestable()` substring checks and the direct-POST assertion in `main.rs:2332–2366`. |
| Shared card resolver | Verified `jellyfin_media_id` → `Route::Detail(id)` even for partial local TV. Never match on title/year, pass a TMDB ID to playback, or assume Available means a usable local ID. Available without a match → “Awaiting library sync” and refresh. Missing movie/TV → sheet. Partial TV without a match → inspect seasons in sheet. Pending/Processing → View in Requests; blocked, deleted, malformed or unsupported → explanatory disabled state. Use separate media and request codes. |
| `views/library.rs::poster_grid` | Only a successful, current **library** result with zero rows and nonblank filter shows “Not in your archive” and “Search Discover for ‘{query}’ →”. Keep Clear available. Loading, error, untouched empty library, unwatched-only, room and collection grids do not inherit the CTA. |
| `views/library.rs::view_collection` | Person and Studio headers include “Search Discover →” even for empty collections. Both bridges call one helper: save source cursor/filter, navigate to `Route::Discover`, select Discover, reset restrictive facets and Peek focus, prefill independent editor with full literal query/name, launch one new search generation. This is a text search, not a complete filmography. Back restores the source. |
| `views/detail.rs`, `state.rs::run_detail_action` | For the current Series with a case-insensitive `Tmdb` provider key and positive numeric ID, add “Request more seasons” beside Identify, opening TV sheet. Local episodes cannot establish completeness. Replace fixed five-action indexing with one visible action list for layout, movement, footer and activation; wrap secondary actions on narrow widths. |
| `views/settings.rs` → Ecosystem | Fetch `/seerr/status` on entry, retry or config change. `active` + JellyfinEnhanced → “Connected via Jellyfin Enhanced · v3.4.1” (actual version, omit if absent); active custom source → “Connected · custom key”; unconfigured → “Not configured”; configured but inactive → sanitized reason + Retry. Unlinked users can browse but cannot submit. Never infer connectivity from a URL, mask or raw app config. |

## Keyboard contract

Use one focus zone in `App.discover` and one activation resolver across pointer, `main.rs::on_key_preview`, `on_key` and footer. Consume each event once. Modal, palette and text editing own their events before browsing; preserve player clip brackets. Only directional navigation repeats. Restore by occurrence (shelf + K, local ID or request ID), then nearest surviving index, after layout. Hover and late batches cannot steal the cursor.

| Input | Transition |
|---|---|
| `g r`, `[` / `]` | Add `r` to `go_to`, chord strip, `visit` and `view`. Enter Discover; `step_tab` selects `[` Discover or `]` Requests in place. Keep independent selections, query, filters and scroll; no history entries for tabs. |
| `/` | Before palette fallback, clear `peek_focus`, dismiss narrow takeover, focus Discover search (switch from Requests). Consume slash. Printable shortcuts are literal while editing. Enter or Down commits current query and moves to results, never activates a card. |
| `h/l`, `j/k` or arrows | Shelves: horizontal clamp; vertical skips empty shelves and restores each shelf’s clamped cursor. Reveal vertically and horizontally via `reveal_shelf_card`; column zero animates to **x = 0.0**, preserving the gutter. Grid: derive columns from actual remaining width, clamp ragged rows, no horizontal wrap. Right edge enters visible dock. Requests: vertical by stable row ID, horizontal among enabled actions. Tab/Shift+Tab moves between visible controls/zones including facets, filters, CTAs, Retry and pagination; reveal after every move/resize. |
| `v` | Toggle Peek; opening focuses first enabled action. Dock only at ≥1040 with room for 356 px and grid, otherwise take over body. Arrows/hjkl traverse rail and similar cards. Left at first action returns to originating card, dismissing takeover. Never leave a hidden ring. |
| Enter / Space | On media: Enter uses shared resolver; Space plays verified local target (Series → resolved playable episode) or opens eligible sheet. Override `space_pauses` even during unrelated playback. On controls activate the named action; Requests Enter inspects by default, Space uses media resolver on row body. Removal only via `can_remove` action and explicit confirmation. Count loaded rows only; Mine compares user IDs, never names. |
| Esc | Close top sheet/confirmation first, then on subsequent presses clear active editor or applied search and return to shelves, release Peek focus (dismiss takeover), then Back. Only current tab’s filters participate. Cancel an armed chord or open palette locally. Never pop two layers per press. |

Update `overlays.rs::{GO_TO,BROWSE}` and `?` hints for `G R`, tabs, `/`, `V`, movement, activation, modal toggles and Escape. Extend `sheet_lists_exactly_the_keys_browsing_handles` beyond Library/Admin to populated Discover, Peek and Requests fixtures (compare union of printable keys). Separately verify chord suffixes, preview interception, nonprintable keys, modal isolation and whole-row scrolling in the short viewport. Keep `every_chord_suffix_reaches_its_route` exhaustive.

## Stage 3 release gates

After the benchmark owner releases CPU, run `./check`. Use `runefind/tests/api_tests.rs::{Upstream,eventually}` with isolated state and synthetic secrets, `client.rs` fake daemon, `state.rs` fake bridge and `main.rs::Rig` with request capture. No production mutations. Record commit, fixture, input trace, expected/actual counts and redacted artifacts per failure.

| Fault injection | Required evidence |
|---|---|
| No custom credentials; Enhanced absent/404, disabled, blank key, unmatched/malformed mapping, config 401 | Zero Seerr calls; unconfigured distinct from access denied. Retry after fixing stub succeeds. Config/env override wins. Mapped happy path sends only `X-Api-Key` to trusted Seerr; Seerr 401 does not become an empty catalog. Missing/ambiguous user link blocks writes. Restart without plugin cannot resurrect discovered key. |
| Distinct sentinel secrets; hostile upstream echoes headers, URL or body on failure | Scan `/config` GET/POST, headers, API and SSE, logs, toasts, tree, CLI plain/JSON stdout/stderr for raw and encoded sentinels; none present. Auto-key absent from config.toml, SQLite/WAL and cache. Masked config roundtrip preserves stored key; server retarget without fresh key rejected. |
| `/seerr/image/{size}/{filename}` | Allow only w185/w342/w500/w780/w1280 and `^[A-Za-z0-9_.-]+\.(jpg\|jpeg\|png\|webp)$` basenames. Reject `../`, `%2f`, double encodings, `http://`, invalid size and separator tricks **before** upstream/cache access. Extract only validated TMDB basenames from legacy metadata. Fixed `image.tmdb.org`, no redirects or credentials. Barrier on identical concurrent reads → one GET, identical bytes; warm disk after restart → zero GETs; separate sizes independent. HTML, oversized, interrupted or failed responses leave no poisoned file or stuck flight. |
| Rapid Enter + click, Esc/reopen, concurrent clients, another title, delayed receipt | Exactly one upstream POST for overlapping identical intent; unrelated title proceeds. Verify mapped user, selected server/profile and exact seasons. Check accepted summary, no-op, 403, 409, timeout after delivery, partial acceptance and failed refresh separately; no false success, duplicate toast or automatic re-POST. |
| Partial show, scrambled season order | 0 special absent; 1 available, 2 pending, 3 processing locked; 4 and 6 selected. Clear → disabled; select all then deselect 4 → `[6]` only. Fail, retry and verify same profile and subset. Cover all locked, no regular, duplicate numbers, invalid dates, 50 seasons and long names. |
| Delayed A→B→A, disconnect, malformed JSON, 500, empty success | Each surface distinguishes empty/error; Retry makes one new read. Preserve local hits, cursor and same-entity data. Older successes/errors never overwrite new route, selection or draft. Verify same-title remakes and movie/TV ID collisions. |

**Visual evidence:** isolated XDG config/data/cache, matching `dark_mode` and system theme, scale 1, deterministic fake daemon and artwork. Navigate by real keys and stable tap targets. Capture marked PNG + corresponding tree after settling, inspect both, and record warning logs.

| Scene, both themes | 1440×900 | 760×520 |
|---|---|---|
| Discover, Search + Peek, Requests, Error → Retry → recovery | Dock and shelf bounds | Takeover, return and reachable actions |
| Movie sheet, mixed TV sheet, long TV list | Default and Cinema, disabled and submitting | First/last row, wrapped error, Clear and retry |

Check actual theme, a single visible focus ring, unique keys, intact corners/shadow, readable pills and unobscured click targets. Verify horizontal return after five right/left moves, tab history, filter versus Peek ownership, Space during other playback, and focus restoration after resize and close.

**Unaided pass:** give a first-time tester a fresh profile and no key or instructions. Ask them to find a missing title from a library miss, inspect a person’s work, play a local match, request only season 6 in Cinema, recover from a staged outage, and find the pending row. Repeat keyboard-only at compact size. Record hesitation, dead ends, accidental actions and outbound counts. Require zero POSTs before confirmation, one accepted request, and understandable guidance when Enhanced is absent.
