# Division 7: Keyboard ownership, navigation and search

Stage 1 design against Runefin `0c7f033`, Rune `080b627`, and the local Rune UI checkout (HEAD `f125cfc`, with working-tree changes). Paths below are relative to `crates/runefin-app/src` unless qualified. This is a proposed contract, not a passing test report.

## First fixes and ownership

One physical keydown targets one visible occurrence in one layer. The app owns route history and media selection; Rune owns editing, modal containment and control focus. The daemon owns catalog and mutation results. A late response, layout change or held key must never retarget an action. Keep pointer and keyboard on the same action handlers. Reference: Post `app/src/main.rs:47–90,126–152` separates pending focus/scroll work from exclusive viewer dispatch.

| Current failure | Required change |
|---|---|
| `main.rs:97–127`: committed search text disables even Player; SyncPlay treats any button as typing. | `is_typing(tx) = tx.text_focused()`. Never infer editing from route, field contents, `open`, or `focused().is_some()`. |
| `main.rs:632`, `overlays.rs:28–46`: returning to `nav-cmd` or `nav-home` steals Space; the sidebar can take letters as typeahead. | Remove forced returns. Restore the actual invoker or the previous media cursor. |
| `state.rs:340–393,900–902,1190`: `prev_route` loses selection, loops on nested Back and survives direct Player route writes. | One transition function for pointer, command, keyboard, playback events and stop. |
| `state.rs:479–517,556–671`: stale Detail targets, missing queue shelf, linear grid moves, several routes without selection. | Derive the navigation graph and action IDs from the same visible rows as the view. |
| `commands.rs:14–55`, `state.rs:731–734,833`, `client.rs:399–418`: double filtering, combined remote wait and stale results. | Rank local rows immediately, merge independent replies by generation, bypass the second ranker for that query. |

### Stage 2 interfaces

Add `keyboard.rs` with `resolve(context, event) -> Decision` (`Native`, `Consume`, `Run(Intent)`), `bindings(context)` and pure movement helpers. `main.rs` adapts Rune events; `state.rs` applies intents. Views supply ordered, enabled targets with stable keys. Use these proposed types as the boundary:

```text
Frame = { route, cursor, filter/sort/unwatched, peek_open, scroll_anchor }
Cursor = { zone, occurrence_key?, fallback_index, preferred_col, control_key? }
Zone = Shell | Hero | Shelf(kind) | Toolbar | Grid | Peek | DetailActions
     | Credits | Seasons | Episodes | Similar | Header | Rows | RowActions
     | Form | Results | AdminTabs | Hud | Popover
Keyboard = { history: Vec<Frame>, cursor, chord_deadline?, route_epoch,
             pending_focus?: (epoch, key), reveals: [(epoch, scroller, target)] }
Target = { occurrence_key, item_id?, detail_id?, playable_id?, enabled_actions }
```

- `push(next)` snapshots the previous frame once, ignores identical routes, and calls `visit`. `back()` pops without pushing; empty history falls back to Home and stays there. Replace Admin tab in place. Player is transient: push the origin once on entering, never push Player on track change or leaving; Esc/`p`/HUD Back pop to PiP, Stop pops only if fullscreen and ends playback. Navigating elsewhere from fullscreen retains the previous non-player origin, never a dead Player frame. Use the same paths for `ReadyToPlay`, `det-back`, `coll-back`, `hud-back-pip` and `stop_playback`.
- Each transition cancels the chord, closes inline editors/popovers, clears outgoing focus and invalidates pending work. Restore by occurrence ID, then nearest surviving index, then first enabled zone. Preserve a pending restored cursor through loading; don't overwrite it with index zero on the first empty frame. Validate `detail.item.id == route_id`, person/studio identity, and library ID **plus request generation** before displaying or acting. Separate Peek requests from route Detail. No Q/D/play against an old payload. For a series use the same resolved next episode as the CTA; never pass a season ID to playback.
- In `poll`, consume pending blur before scheduling any replacement focus, not after it. Resolve only mounted keys in the current epoch via `tx.focus_when_shown(key, true)` or mount callback. Batch vertical and horizontal reveals after layout with `tx.scroll_into_view_in`; discard stale requests. Restore the visible ring and scroll on resize, Back, deletion and list replacement. Hover never changes keyboard selection. One visible cursor, not simultaneous hero, card and sidebar rings.
- Selection is by occurrence, not media ID alone: e.g. `(shelf, item, occurrence)` and queue **entry** ID. Use the shared Home rows from Division 2, including the exact rendered queue slice. Preserve remembered hero button and shelf columns. Use the same computed column count as layout, based on actual available width and actual Peek visibility.

## Dispatch and focus

Pinned Rune `rune-runtime/src/runtime/input/keys.rs:239–328`: with no focus the app gets an early turn; with focus, element handlers, native activation and editing can win before `on_key`. A guard solely in `on_key` cannot fix focused Space, Return, Tab or repeated activation.

1. Keep `cx.keyboard_focus_only()` and opt into `cx.press_on_return()` in `view`. Install a **scoped** `on_key_preview` on the active content root for owned spatial keys, chord interception, repeat filtering and Player Space. Call the same resolver as `on_key`; returning handled must stop propagation. Never run an action then return `false`. Leave other events native. Do not intercept mounted editors, modal children or segmented arrows from the background.
2. Top layer first: palette or sheet exclusively, armed confirmation, text editor, pending chord, Player popover, Player, ordinary route. Cancel a chord on entering any higher layer. Ctrl/Cmd+K toggles the palette outside sheets, including from a field; let the open palette's own handler close it. No stacked palette over a sheet. Outside editing, Ctrl/Cmd+B or Ctrl/Cmd+`\` toggles sidebar except in Player. Suppress unrelated modified shortcuts; preserve text, IME, clipboard and selection commands. Fold ASCII case for plain letters, preserve shifted punctuation and explicit Shift bindings.
3. `tx.text_focused()` protects printable keys including Space, `/`, `?`, `g`, `t`, arrows and Backspace. Tab/Shift+Tab traverse fields and controls. Enter invokes the field's submit once. Esc closes an owning modal, clears a Library editor, or blurs a standalone field via `tx.blur()`. Do not spend an extra Esc on an ordinary button. Cancel pending chords on field focus, navigation, sidebar toggle, overlay open, window focus loss and timeout (1.5 s; `poll` + `tx.wake_after`). Unknown printable suffix cancels with brief feedback, never fires its ordinary action; a direction arrow or Tab cancels and proceeds normally. Esc/Backspace cancel only the chord.
4. Admit `tx.key_repeat()` only for movement, scrolling, seek, volume, frame step and delay; leave native editing repeats alone. Block repeated activation **before** focused button/default-submit handling, including confirm, queue, download, clip export and palette execution. Ensure held Enter cannot arm then confirm, or activate a different layer after dismissal.
5. Backspace outside an editor follows Esc: disarm confirmation → dismiss top overlay → cancel chord → close popover → clear Library filter → back. Each press resolves exactly one applicable layer. In palette input Backspace edits; Esc dismisses the root palette (pop a submenu first). In a modal with an editable field, Backspace never navigates. Home with no previous frame stays put.

### Focus inventory and edits

| Surface | Implementation |
|---|---|
| `views/library.rs:55–105`; Rune UI `search_bar.rs:28–30,159–170` | Keep `is_active` for rendering only. Make collapsed pill an explicit stop. `/` focuses `lib-filter-input`; Enter keeps text, closes editing and returns to grid. On focus loss collapse empty bar, retain applied text. Both native Esc and route Esc use one `clear_filter`: clear/close, blur, reset cursor, issue exactly one `FetchLibrary` with current library/sort/unwatched and empty filter. Preserve query per Library frame; no foreign route clears it. Ignore obsolete replies even for the same library. |
| `main.rs:625–632`; Rune UI `palette.rs:299–323`, `palette/state.rs:487–491` | Remove `.focus_return("nav-cmd")`. Snapshot origin before open. On Esc, Ctrl+K, outside press or run, invalidate search, then restore prior mounted control or media region; blur if previously unfocused. If action navigates or opens a sheet, destination wins. |
| `overlays.rs:16–54,86,96,136,215` | `ModalSheet` traps Tab only while visible. Replace fixed returns with optional actual invoker. Cover CreateUser name/password, CreateApiKey app, Identify query/year, AudioOutput, TrackPicker, Shortcuts. Name Enter advances to password; password/app Enter validates and submits; invalid input stays focused. Wipe password on every exit. Identify Enter flushes pending search, not first result; Tab reaches results. Esc/Cancel/outside share cleanup. TrackPicker handles `z/x` locally or removes caps. |
| `views/syncplay.rs:72,127,138` | Room name Enter → `create_room`; users/minutes Enter → `find_movies`. Valid submit blurs; failed validation retains focus. Standalone Esc blurs without leaving route. Buttons don't count as fields. |
| `theme.rs:343–464`, `views/home.rs` secondary, `views/player.rs` HUD, PiP and popover rows | Give `ghost_action`, `primary_cta`, `glass_cta`, `secondary`, `hud_tool_button`, `pip_icon_btn` and custom pressable rows stable keys, button role, explicit focusability and visible focus ring. Include sidebar toggle, close, copy, toast dismiss and TabBar controls. Disabled/unmounted controls are absent from traversal. Keep native `Button`/`ConfirmButton` activation. |
| `views/mod.rs:228`, `detail.rs:324`, list/grid regions | Replace per-card Tab stops with one keyed focusable region per shelf/grid/list. Focus change synchronizes zone. Region `on_key` owns Enter/Space before native button behavior. Render selected occurrence ring and accessible label. Expose inline actions by row navigation or equivalent Q/D shortcuts; never leave a pointer-only action. Click updates model before blur or route change. |
| Rune UI `settings/shell.rs:379–384`, Segmented, TabBar | Isolate sidebar `focus_group().focus_follows()` typeahead from app shortcuts via scoped preview or opt-out. `j/k` and arrows select nav rows, Enter/Space commit, `l` returns to content, `h` stays at edge. Do not navigate just by tabbing through. For Segmented, native arrows change value, letters navigate controls. TabBar needs focusable tabs or a roving stop. |

Use explicit fallback focus when the focused node disappears (Peek closes, HUD hides, mutation removes row). Test Rune rescue before considering a window-wide `no_focus_rescue`; do not trade an accidental toast focus for a permanent Tab reset.

## Spatial contract: all 11 screens

`h/l` = Left/Right, `j/k` = Down/Up unless noted. Skip hidden, empty and disabled zones. Tab walks **sidebar → header → route zones in the order listed → PiP controls**, Shift+Tab reverses. Each button/field is a stop; composite regions enter at remembered selection. With no focus, seed the active zone first. Cycle at ends within the active surface. An overlay has its own cycle and restores the invoker on escape. Use keyed ordered stops, not thousands of poster buttons. `tx.focus_next_in` / `focus_previous_in` can walk mounted scopes; explicitly implement cycling at boundaries.

**Activation defaults:** Enter and Space press the focused control. For media regions Enter opens Detail unless marked Play; Space plays the selected playable target when idle or toggles current playback when active. `q/d` queue/download only an eligible visible media target. Esc and Backspace use the layer order above on every route. At a spatial boundary keep selection stable, expose a visible edge, and leave Tab/back available. No event should accidentally scroll or trigger the layer behind it.

| Route, entry and Tab order | Horizontal | Vertical | Enter / Space exceptions |
|---|---|---|---|
| **Home**: `hero-play`, `hero-details`, `hero-queue`, `hero-dl` → Continue → Next Up → Tonight's Queue → Recently Added. First populated zone if no hero. | Cycle four hero controls in order. Wrap cards **within** each nonempty shelf; singleton stays. | `j` from hero enters first shelf. Move between rendered shelves, skipping empties. `k` from first returns to remembered hero control. Clamp vertical ends. | Hero invokes exact CTA (Details uses series ID when present); Enter on queue plays without dequeue. Include View All as a stop where rendered. |
| **Library**: toolbar (filter, sort, unwatched, Peek) → `lib-scroll` grid (entry) → `lib-peek` Play, Detail, Queue, Download, credits. | Toolbar walks controls; grid stops at row ends except `l` at right edge enters visible Peek. `h` there returns to grid. | `k` on first row to toolbar without changing column; `j` back. Peek walks actions. | `/` edits. `v` toggles Peek at width ≥1040, syncs selected ID once; close/resize restores grid. At narrower width hide hint and explain unavailable on `v`; Detail exposes equivalent actions. |
| **Detail**: Back → Play (entry) → Queue → Download → Watched → Identify → credits → season tabs → episodes → similar. | Walk controls or similar cards; tabs and episodes change season. | Move between zones; within episodes step rows, exiting at first/last. | Enter plays episode, opens similar or credit, or invokes exact CTA. `[`/`]` change season from any nonediting zone, clamp, reset episode and prefetch via shared `set_season`. Initially select `next_episode` season/row. Q/D use episode, similar card or CTA target by zone. |
| **Person**: `coll-back` → `coll-scroll` filmography (entry). | Grid, no Peek. | `k` from top to Back; `j` returns. | Enter opens selected Detail; Space uses media rule. Empty → Back. |
| **Studio**: `coll-back` → `coll-scroll` titles (entry). | Same grid with independent frame. | Same as Person. | Same as Person; no hidden Library selection. |
| **Queue**: Clear, Play next → `queue-list` (entry) → selected row Remove. | Header walks controls; `l` row → Remove, `h` returns. | `j/k` rows, retaining action column if available; top `k` to header, `j` returns. | Enter plays row without popping; only Play next pops. Confirm Clear. After remove keep nearest entry. Empty → `queue-browse`. |
| **Downloads**: Refresh → `dl-list` (entry) → selected Play, Delete. | Row → Play → Delete and reverse. | As Queue; top links to Refresh. | Enter plays playable row. Gate Delete with confirmation, surface unavailable playback rather than sending bogus ID. |
| **SyncPlay**: Refresh, Leave, room name, Create, Join rows, users, minutes, anime, Find, `room-results`. | Walk controls in row; grid on results. | Walk rows, enter results, top exits to Find. | Native field rules above. Enter joins selected group or opens result Detail. Space toggles controls or plays result. |
| **Admin**: Refresh, Scan, `admin-tabs`, active tab rows/actions. | Walk row controls; on tabs cycle. | `j/k` step actual rows retaining action column. Scroll read-only Daily Ops/log content; link top to tabs. | `[`/`]` wrap `ops/users/tasks/keys/logs`, no history push; share `on_pick`. Enter/Space invoke user controls, task run/stop, key controls, log selection. Delete/revoke require two discrete presses; Esc disarms. |
| **Settings**: first enabled appearance control → playback → subtitle/track preferences → ecosystem → remaining rendered actions. | Walk controls; segmented arrows change value. | Walk rows, preserving nearest control; reveal section. | Enter/Space toggle, choose or open sheet; restore exact opener. |
| **Fullscreen Player**: cinema root → visible HUD controls in view order, including Stop and timeline → active popover replaces cycle. | Seek −/+10 s, Shift+Left/Right −/+60 s. Popover walks choices instead. | `k`/Up volume +5, `j`/Down −5, clamp 0–150. Popover walks rows instead. | Space **always** toggles pause in cinema, including focused HUD/popover, never through a sheet. Enter activates focused control/choice, otherwise skips active segment or reveals/focuses `hud-play-toggle`. Tab reveals HUD before traversal. Esc/Backspace close popover to trigger first, otherwise PiP. |

Grid algorithm: for `n > 0`, `cols = max(1, rendered_cols)`, normalize index to `n−1` at most. `(r,c) = divmod(i,cols)`. Horizontal candidate must exist in the same row; only successful horizontal input changes `preferred_col`. For an existing adjacent row use `min(row_start + preferred_col, n−1)`, otherwise take the zone edge above. Preserve the preferred column through short rows. For shelves remember each visited column and clamp on re-entry; seed unvisited shelves from the source column. Wrap by modulo only on nonempty rails. Empty data exposes toolbar/Back/retry, never an artificial index.

## One shortcut registry

Give each binding `context`, exact modifiers, key sequence, action, label, availability and repeat policy. Generate `overlays.rs:616` help, `main.rs:498` footer, ChordBar, hero/Peek caps and `views/player.rs` HUD from the same resolved bindings as dispatch. Help may group by context; footer and caps must describe what **this press here** does. Lowercase letters mean unshifted keys. Each listed action has a dispatch test and no pair wins the same context.

| Context | Effective bindings in addition to route table |
|---|---|
| Outside editors/sheets | Ctrl/Cmd+K palette; `/` Library filter or palette elsewhere; `?` help; `t` toggle and save light/dark. Browse: Ctrl/Cmd+B or Ctrl/Cmd+`\` sidebar, `,` Settings, `p` fullscreen if playing, `v` Library only, `q/d` eligible target only. |
| Browse `g` prefix | `h` Home, `m` Movies, `s` Shows (include Jellyfin `tvshows`), `y` YouTube, `q` Queue, `d` Downloads, `p` SyncPlay, `a` Admin Daily Ops, `,` Settings. Resolve by library type then name, report missing library. No Player fallthrough into browse keys. |
| Cinema | `p` PiP, `a` rewind subtitle line, `s` skip segment, `,`/`.` frame back/forward, `[` mark in, `]` mark out and export/share, `z/x` subtitle delay −/+0.1 s, `u` tracks, `o` output, `c` chapters. Add `m` mute, `r` speed, `n` queue next. Stop via Tab + Enter. |

Current help's Navigation and Cinema rows and all nine chord suffixes have handler branches; that does not prove dispatch. Today's footer overpromises movement, Enter and play on unimplemented routes. Never display future bindings before wiring them. Hide `Enter` on hero Play when another control owns it. Label Space “pause/resume” versus “play” versus “activate” by owner. Label HUD Back by destination, not “Library”. Add seek, volume, mute, speed and next caps. Show disabled reason for empty chapters, missing segment/queue, or unavailable action. Track dialog `z/x` currently blocked by `main.rs:46`; route locally to the same rounded delay helper as HUD and persist once.

In Player, `u/o/c/r` toggle or replace one popover. Focus current enabled row in `player-popover-anchor` (`pop-aud-*`, `pop-sub-*`, `pop-adev-*`, `pop-speed-*`, `pop-ch-*`); keep choices visible. Esc restores trigger. Touch HUD on every owned key and suspend auto-hide while navigating controls/popover. When hiding or leaving, clear outgoing focus. Timeline supports keyboard seek. `[` clears old out; `]` requires start and strictly later end, otherwise report why. HUD Share must reuse existing end. Reset marks on accepted export and item change. No repeat exports.

## Ctrl+K: preserve hits and keep local work independent

**Observed boundary.** `runefind/src/db.rs:550–595` searches FTS5 then filters to Movie/Series/Episode/Video. The sampled catalog had 71 movies + 37 series + 982 episodes + 77 seasons = 1,167; only 1,090 are eligible there. `client.rs` requests 30, `commands.rs` takes 12 and duplicates Play/Open. Rune UI `palette/state.rs:115–161` re-scores title/subtitle/aliases and drops nonmatches. A specialist's match-tier simulation on the sample lost 4/4 `villeneuve`, 3/3 `ghibli`, 2/2 `a24` hits. These are diagnostic examples, not Rust benchmark results. `/search?seerr=true` awaits Seerr before returning local rows and suppresses failures (`runefind/src/api.rs:282–303`). The audit saw missing Seerr configuration and ~1.2 s combined waits. Live remote success remains unproven.

1. **Immediate fix:** split `Search { seerr:false }` from `/seerr/search`; keep existing API compatible. Add `{session, revision, query, source, result}` to request/response envelopes in `client.rs`. Increment session on open/close, revision on every edit including clear. Clear previous rows, selection, timers and loading/error state. Reject mismatched session/revision/query even for A→B→A. Independent bounded latest-wins work per source; no Seerr head-of-line blocking. Surface non-2xx/timeout as source status, never a selectable fake action.
2. **Full local coverage:** add a read-only slim `GET /index` in `runefind` plus shared core model and `FetchIndex`. Snapshot all 1,167 records, including Season, on startup and `sync.updated`. Include ID, type, title/original title, year, series ID/name, season number/ID, episode code, directors, studios, provider type/TMDb ID. Build folded fields off the input path; atomically replace on newest success and retain last good snapshot on failure. Seasons open parent Detail at the selected season after payload validation. Episode-only and season-only credits must not open empty pages: extend `items_by_person` and studio queries to project those credits to distinct parent titles, retaining direct titles and falling back to an accessible episode where appropriate. Do not silently drop directors. Until index is ready use cached Home + independent FTS. Do not claim complete coverage from FTS alone.
3. **Ordering:** `commands::items` memoizes by query, index revision, action availability and source revisions. Empty query shows navigation, libraries, continue watching, actions and themes only. Score local names including director/studio entities, original titles, navigation, actions and themes immediately. Exact → prefix → word/credit → substring → series/code → fuzzy, deterministic tie by title/type/ID. Titles have plain names, metadata in subtitle. Enter opens; explicit `play <title>` resolves only playable targets. Use `person:`, `studio:`, `open:`, `season:`, `play:`, `theme:` IDs and existing `nav/lib/act` routes. Build themes from `DirectionTheme::ALL` plus Screening Room, restore `config.theme`, save via `SaveConfig`. Include sync, scan, audio, tracks, MAL, dark/light and help with real availability.
4. **Merge:** show up to 40 local, 8 new FTS details hits and 6 Seerr rows per page, with keyboard-accessible More for overflow. FTS from two characters, Seerr after 250 ms stable input and ≥3 characters. Dedupe by occurrence/action identity and `(movie|tv, tmdb_id)` for remote. Lock explicit selection to stable action ID on refresh; no late prepend stealing Enter. Remote requests require a clearly labeled requestable result and confirmation; never dispatch for Pending, Processing, Partially Available, Available or a stale selection. Keep non-action status outside selectable list. Move blocking key resolution off the async worker; invalidate configuration-dependent cache on settings change. Never require remote credentials for local tests.
5. **Prevent second filtering:** add opt-in caller-ranked mode to Rune UI `PaletteState::hits` and `key` via one shared hit builder. For the exact active query/revision emit supplied order with safe title highlight indices (empty for metadata hits); preserve default `rank_with_subtitle` for other consumers. Reject stale caller-ranked snapshots on Enter, recompute or wait for current rows. Test rendered hits and execution, not only `commands::items`. Keep shared checkout edits isolated. If upstream changes are unavailable, use an app-owned ranked result list within a scoped sheet rather than relying on title aliases to preserve arbitrary FTS hits.

Target warm local input-to-selection within one 60 Hz frame. Measure release p50/p95 across actual index plus entities, cold load separately, with remote delayed/offline. No timing claim until measured.

## Automated acceptance

Move inline `main.rs` key tests to `#[cfg(test)] mod key_tests;`. Pure tests use fixture `App`, fake `DaemonBridge` channel pair and `Tx::default()` only for non-focus logic. Add injectable Player command sink (or feature-gated fake engine across crates); assert exact command counts and IDs without mpv. Supply in-memory config, deterministic clock, fixture artwork and no setup/network. Use production view, fonts, `poll`, `on_key`, and all preview handlers. Harness sketch using pinned Rune:

```rust
let spec = AppSpec {
    fonts: fonts::FONTS, families: fonts::FAMILIES,
    poll: Some(poll), on_key: Some(on_key),
    ..AppSpec::new("runefin-test", size, App::new, view)
};
let mut rt = spec.with_state(fixture).headless_runtime(size, Env::new(true, 1.0));
for _ in 0..3 { rt.frame(1. / 60.); }
rt.key(event);
for _ in 0..3 { rt.frame(1. / 60.); }
let focused = rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key);
```

`rt.key` queues, `frame` dispatches with delta time. Use `rt.update(|_, tx| tx.focus(key, true))` only to isolate controls, `rt.click`, `rt.find`, `rt.state` and channel drains for evidence. Reachability tests start from real route entry, never forced focus. Drive `Key::Text(" ")`, `Key::Command` with platform modifiers, `Key::Tab` with Shift, and arrow equivalents. Use bounded frame settling and an injected clock for chord/debounce tests. Each numbered scenario is independently executable; parameterize alternatives.

| ID | Unit / reducer input → assertion |
|---|---|
| U01 | All nine `g` suffixes from another route → exact route, chord cleared. |
| U02 | `g s` with renamed `tvshows`; missing Movies/YouTube → correct ID or feedback. |
| U03 | `g` then Esc, unknown, arrow, timeout → cancel, no unintended action; arrow moves once. |
| U04 | Caps Lock letters, Alt+j, Ctrl+j, Shift+? → correct normalization and no modifier leakage. |
| U05 | Grid lengths 0/1/cols−1/cols/cols+1 → no underflow, row spill or invalid target. |
| U06 | Short last row then Up → preferred column restored; resize retains ID. |
| U07 | Home absent hero, empty middle shelf, queue duplicates → visible order and distinct entries. |
| U08 | Library → Detail → Person → Detail → Back ×3 → same Library cursor/filter. |
| U09 | Detail → ReadyToPlay → Esc → Esc → origin, no duplicate Player frame; Stop from PiP stays put. |
| U10 | Stale Detail/Peek/library responses → no wrong Q/D/Enter/Space, newest generation wins. |
| U11 | Season default and `[`/`]` edges → next episode or correct reset and artwork prefetch. |
| U12 | Admin `[`/`]` across all five tabs → wrap and no history growth. |
| U13 | Queue/delete refresh removes current occurrence → nearest survivor or empty fallback. |
| U14 | `]` before `[`, reversed/equal endpoints, valid range, new item → exactly one valid export and reset. |
| U15 | `z/x` via HUD and keyboard → same rounded value, one save per change. |
| U16 | Search A→B→A, close/reopen, slow remote and malformed response → no obsolete rows or blocked local hits. |
| U17 | Full fixture index → all 1,167 IDs addressable, seasons open parent, episode-only directors resolve. |
| U18 | Registry × route × layer → unique winner, every displayed hint has an enabled handler. |

| ID | Rune headless input → visible result and side effect |
|---|---|
| R01 | Home `l/l/Enter` → hero Queue once, no play. Repeat for all four CTAs and arrows. |
| R02 | Hero `h` wrap, `j`, shelf `h/l` wrap, `k` → remembered hero button. |
| R03 | Uneven shelves through queue and back → remembered columns, both scrollers reveal selection. |
| R04 | Home shelf Enter vs Space, queue entry Enter → Detail vs play vs play without pop. |
| R05 | Library `/`, type `gjkt /`, Enter, `l`, `t`, `/` → text isolated, movement/theme live, editor reopens. |
| R06 | `/` then outside click; committed filter Esc → blur, clear, exactly one unfiltered fetch. |
| R07 | Applied filter → fullscreen → Space, Esc → pause once, PiP, filter preserved. |
| R08 | Grid top `k`, toolbar traversal, sort arrow, `j` → same grid column and intended sort. |
| R09 | Peek `v`, right edge `l`, `j/k`, Enter, `h`, close/resize at 1039/1040 → correct target and focus recovery. |
| R10 | Detail rail and credits Enter → exact action and nested Back; `]`, `j/k`, Enter → correct episode. |
| R11 | Similar card Enter then Back → same card; Q/D target card not episode. |
| R12 | Person and Studio each: arrows to final partial row, Enter and Back → correct item and ring. |
| R13 | Queue `j/l`, Remove, empty Browse; header Play next → one mutation each. |
| R14 | Downloads `l/l`, arm Delete, Esc, rearm, confirm → no early delete, one confirmed delete. |
| R15 | SyncPlay field type `gt /`, Tab to button, `t`, `g h` → literal text then working globals. |
| R16 | Room Enter, users/minutes Enter, Join and results grid → exact request and blur on valid submit. |
| R17 | Admin tabs, `j/k` rows, horizontal action, logs scroll → correct row and visible focus. |
| R18 | Delete user/revoke key held Enter then Esc → no mutation; two separate presses → one. |
| R19 | Settings segmented arrows vs `j/k`, choose output, Esc → value change and opener restored. |
| R20 | Ctrl+K type, close via Ctrl+K/Esc/outside; Space → no accidental palette reopen. |
| R21 | `g`, Ctrl+K, Esc, `t`; `g`, Ctrl+B; `g`, nav click → no stale suffix capture. |
| R22 | `?`, Tab/Shift+Tab, Ctrl+K, Esc, Space → sheet contained, no stacked palette or Home jump. |
| R23 | CreateUser empty submit then valid password Enter → validation then one request; cancel/submit both wipe password. |
| R24 | CreateApiKey empty then edit/Enter → error clears and single valid request. |
| R25 | Identify title/year Enter → one current search; Tab to result, Esc → no accidental match. |
| R26 | TrackPicker `z/x`, AudioOutput row Enter, Esc → correct scoped commands and return. |
| R27 | Player `u/o/c/r`, arrows, Tab and Enter → focused choice, no background seek; Esc twice → trigger then PiP. |
| R28 | Hidden HUD Tab, focused Stop Space, Enter → reveal, pause only, then stop. |
| R29 | Player seek, Shift+seek, volume bounds, `m/n/a/s/,/.` → exact Player/daemon commands, no Settings. |
| R30 | Held `q`, Space, `]`, modal Enter → one action each; held direction still advances. |
| R31 | Palette `villeneuve`, `ghibli`, `a24`, `dune` → metadata hits survive `hits` and Enter executes highlighted ID. |
| R32 | Delayed Seerr while moving highlight → same selected ID; available/pending results cannot request. |
| R33 | Palette action, library, director, studio, theme and `play` → correct route/request; theme survives reload. |
| R34 | Keyboard → pointer card selection → keyboard, disappearing focused control and toast → model/ring agree, no stolen Space. |

**Reachability gate:** enumerate expected visible actions independently from rendered pointer controls and fixture rows, not from the binding registry. Breadth-first walk the pure graph from each entry using directions, Tab, reverse Tab and zone keys. Replay shortest paths through Rune for every control class and boundary occurrence; verify every enabled occurrence has a path and a finite escape path. Treat an unkeyed pressable, focus on an unmounted node, action with no keyboard equivalent, or a region reachable only via forced focus as failure. Include 900×700 and 1360×860, empty/loading/error states, long lists, active PiP, and all modal/popover variants. Report missing IDs and shortest failing trace. Check real-window IME, keyboard repeat, focus rescue, HUD auto-hide and ring clipping separately if headless cannot reproduce them.

**Landing order:** guard/filter and history regressions → shared resolver and focus helpers → route zones and reveal → isolated search and ranker → generated hints and graph gate. Run `cargo test -p runefin-app key_tests`, affected daemon and Rune UI tests, then `./check`. No Stage 1 source edits. Runtime focus timing, ranked-mode integration, native player dispatch and live Seerr success require Stage 2 verification.
