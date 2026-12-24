# Division 12 · Top Bugs & Fix Plan

Stage 1, source baseline `0c7f033`. Five audits: UI events, player, daemon, tetrapod metadata and Rune headless. No product changes. Paths below use `A` = `crates/runefin-app/src`, `P` = `crates/runefin-player/src`, `D` = `crates/runefind/src`, `C` = `crates/runefin-core/src`.

**Immediate operational finding:** during inspection a manual debug daemon held TCP 7878 while `runefind.service` repeatedly restarted (973 restarts observed). TCP health worked while the Unix socket refused connections. Recheck ownership, choose one supervisor and restore both listeners before relying on live tests. No service was stopped. Treat persisted download errors as potentially sensitive; inspect without printing tokens and rotate any exposed credential.

## Evidence and scope

- **R** = reproduced at the named boundary. UI: 17 scratch Rune Runtime probes; visuals: six release-binary runs, all exit 0 despite visible failures. Daemon: isolated stub/DB copy except live listener observation. **M** = separate libmpv 0.41 software-render harness, not Runefin end to end. **L** = live metadata or simulation using it. **S** = source trace, needs reproduction. A reproduced precursor does not prove a downstream write.
- UI review covered 113 press, 3 hover, 1 drag, 6 pick, 1 change and the global key handler, plus related submit/confirm/pointer paths. No double fire found on cards, HUD, PiP or popovers; destructive closures capture IDs. Drag exit cleared preview. List shrink caused dead selection, not a demonstrated panic.
- The live daemon and release binary were not proven identical to HEAD. No live library playback, GPU validation, full workspace check or new permanent test suite is claimed. Scratch artifacts under `/tmp/opencode/{rf-stage1,rfmpv,rfreview}` are disposable, not prerequisites.

## P0 · Block release

Order by risk of secret disclosure, data loss or acting on the wrong target. Each row gives the regression to land with the fix.

| ID / evidence | Failure and source | Fix and acceptance test |
|---|---|---|
| 01 R daemon | Upstream 500 embeds the Jellyfin URL token in `downloads.error`, GET `/downloads` and SSE (`C/jellyfin.rs:72`, `D/proxy.rs:220–229`). Permissive CORS broadens exposure (`D/api.rs:122`); browser access not tested. | Authenticate via header, strip URLs before formatting errors, scrub old rows, restrict origins. Force 500 with a sentinel token; it must not appear in DB, responses, events or logs. |
| 02 R daemon | Startup removes/rebinds an existing socket **before** detecting a port conflict, after starting DB/sync (`D/main.rs:19–55`). | Acquire exclusive ownership before side effects. Never unlink a responding socket. Launch B over A: B exits nonzero without syncing and both A health endpoints still work. |
| 03 R daemon | Two downloads for one ID truncate the same `.part`; one renames while the other still writes. A completed file can have correct length and wrong bytes (`D/proxy.rs:157–201,252–288`). | One job per item, unique temporary files, validate before atomic publish and check DB commit. Duplicate POST during slow transfer, then truncate second response: one upstream GET, one terminal state, exact bytes. |
| 04 M + S | `loadfile` returns success for 404/502 then `END_FILE` error −13; unavailable `time-pos` becomes zero. After switching A→B, A's position persisted ~64 ms in mpv. Back or a poll could erase resume or mark B watched at ≥92% (`P/lib.rs:451–465,561–585,722–742`, `A/state.rs:1171–1182`, `D/api.rs:679–699`). | Bind events to load generation and playlist entry; reset duration, preserve requested resume until valid telemetry, suppress writes before matching load. Handle immediate and async errors, clear surface, offer retry. Resume at 40 min then fail/back; switch A at 95% to delayed B: assert **no** zero or A-derived writes to B locally or remotely. |
| 05 R UI + S | Enter while NEW loads plays OLD; Space/D/Q use the same stale detail. Late OLD displaces NEW (`A/state.rs:479–487,799–816`). Identify A results can be applied to B with image replacement; year persists (`A/overlays.rs:165–206,300–305`, `A/state.rs:932`, `A/views/detail.rs:119`). | Bind payloads and actions to route ID + request generation, isolate peek, reset year and results. Deliver NEW then OLD; early keys send nothing, NEW stays. Close Identify A, open B, deliver A: no results or Apply for A. Use a recording fake, never live metadata writes. |
| 06 R UI + S | Share with marks 10–20 and playhead 500 requested 10–500; old marks may cross loads (`A/views/player.rs:343–353`, `A/state.rs:943–944`). | Export only the confirmed pair, reset on load/success. Capture fake exporter arguments and assert 10–20 exactly, no inherited marks or actual upload. |

## P1 · Repair core workflows

| ID / evidence | Failure and source | Fix and verification |
|---|---|---|
| 07 R UI | Detail → Play → Esc traps Back; Person can ping-pong. A nonempty blurred filter suppresses global keys, Esc can clear text without refetch (`A/state.rs:340–346,899–902,1189`, `A/main.rs:97–127`). | Push/pop history once, centralize player transitions. Scope typing to actual focus and filter Escape to Library; refetch on clear. Home→Detail→Player→Esc twice ends Home. Repeat with Person; `/ a Enter` must leave arrows, V and player U usable. |
| 08 R visuals | Settings sections clipped at both sizes, footer y=134. Filter preserves stale scroll. At 800×600 Unwatched, Peek and footer hints clip. Suspect `A/main.rs:579` body sizing; `A/views/library.rs:35` peek breakpoint. | Give settings scroller bounded height, reset scroll on new filter, wrap/collapse narrow actions. Assert section visibility, footer bottom, first result on-screen and hit rectangles inside viewport in all four cells. |
| 09 R UI + S | Tab to card C then Enter/Q acts on A/hero. Ctrl+K then Enter can play prior search. Concurrent filter, sort, play and config replies can win out of order (`A/views/mod.rs:228–248`, `A/main.rs:260–298`, `A/state.rs:726–743,833–836`, `A/client.rs:227–236`). | Align focus and selection, clear palette results, reject stale query/generation, cancel pending play on Stop/navigation, serialize preference writes. Reverse response order, assert latest intent only; focused ID equals command ID. |
| 10 L + S | External subtitle entries counted as embedded mpv tracks; no sidecar load. Automatic and manual choices disagree with media (`A/state.rs:853–859`, `A/views/player.rs:1025–1026`, `A/overlays.rs:458`, `P/lib.rs:564–583`, `D/proxy.rs:236`). | One resolver using actual mpv track list and Jellyfin identity. Proxy sidecars without credentials in UI, load after matching `FILE_LOADED`, persist offline. Test external-first + two embedded, external-only, missing sidecar, manual pick, offline replay. Check rendered language, not just selected label. |
| 11 R UI + S | Audio picker wipes series secondary sub, leaves stale active decision; load drops secondary (`A/overlays.rs:403–514`, `A/state.rs:886`). Overrides bypass signature matching (`D/api.rs:518–531`). Decision parser accepts nonexistent IDs and missing decisions (`C/decider.rs:170–219`); signature omits forced/default/external flags (`:18–35`). | Shared track update path preserves both subs. Validate candidates by type; fall back on malformed choices. Rematch changed layout by semantics or prompt. Save dual subs, change audio, reopen different-layout episode; verify both tracks or explicit unavailable state. |
| 12 R daemon + S | DELETE during transfer resurrects row; failed `.part` survives. Crash, stalled read or failed replacement leaves stale state. Progress can persist hydrated `completed` after deletion (`D/api.rs:839–853`, `D/proxy.rs:181–303`, `D/db.rs:302–315`). | Extend 03 with cancel/join before delete, read timeout, cleanup on failure/restart, preserve previous good file until commit. Derive offline state only from downloads. Test delete mid-body, restart, stall, failed replacement, DB write failure and offline reload. |
| 13 S | Failed played-only call not queued; flush deletes newer pending progress by ID; stale sync overwrites local changes (`D/api.rs:699–702`, `D/sync.rs:14–41`). | Persist independently retryable intent, acknowledge exact revision only and merge snapshots without losing newer progress. Fail only PlayedItems; block flush/sync, advance local position, unblock and verify newest survives restart. |
| 14 R daemon + S | Local `bytes=size-` returned full 200; `-0` panicked in debug (`D/proxy.rs:437–461`). Prewarm trusts stale files, shared temp names and unbounded `.bytes()` on ignored Range (`:62,104–143`). | Distinguish ignored, satisfiable and unsatisfiable; return 416 + `Content-Range: bytes */N` for unsatisfiable. Bound reads, require matching 206 and validator, single-flight and cap disk use. Run range suite below before optimizing seams. |
| 15 M + S | Truncated 60 s stream paused at 14.8 s with `eof-reached=yes` and no END_FILE; default hook delayed 404/502 ~3/7.4 s vs ~0.05/0.06 s disabled. Engine exit only logs; sends silently fail (`P/lib.rs:104–131,280–306,561–585`). | Observe EOF separately, distinguish premature end, retry from last valid time. Disable unnecessary hook for proxy, bound timeouts. Publish engine failure and tolerate invalid cosmetics. Test truncated seek, real EOF, bad scale, dead receiver and retry. |
| 16 R DB copy | FTS deletes scan unindexed ID under shared mutex (`D/db.rs:85,234,279`, `D/lib.rs:18`). SQLite replay: 1,167 items 0.23 s; 10,503 items 13.0 s, 12.8 s deletes. Not measured HTTP latency or a proven SQLite lock error. | Delete by rowid, skip unchanged rows, isolate blocking writes and WAL readers. Check query plan, record p50/p95 `/home`, search and stream-open during 10k sync vs idle. |

## P2 · Follow-up regression ledger

| Boundary | Findings → action and check |
|---|---|
| Rendering M/S | Post-stop renders and 2.5 s delay surviving next file (`P/lib.rs:412–413,580–590`). Consume frames but gate presentation by generation, explicitly set zero delay, send final inactive state (`A/state.rs:974`). Cycle 100 times; no new surface after Stop, stable fd count. |
| GPU and lifecycle S | Detached worker, synchronous property/control work on render thread, slot starvation, ignored import errors, resize not driven (`P/lib.rs:102–118,408–549,593–630,722–736`). Join on quit, use async control, consume skipped frames, fall back after repeated import failure. Coalesce/cap resizes and redraw paused. Add RAII to partial setup (`P/dmabuf_pool.rs:178–218`, `P/lib.rs:276–321,392–394`). Test held leases across pool replacement, exhaustion/release, failed init, paused resize and quit on hardware. No normal-path fd leak, hard deadlock or wrong-pool release proven. |
| Cache R/S | mpv opens `bytes=0-`, bypassing finite cached head (`D/proxy.rs:354`); 23 cached items used ~380 MB. After 14, combine cached prefix with validated contiguous remainder only for same representation. Delay upstream and check first-byte time and exact seam; invalidate on replacement. Reuse HTTP client (`:393`), prune removed titles only after successful complete sync. |
| UI R/S | Clamp shrinking lists and handle absent hero (`A/state.rs:565–571,793,906–907`); reset pending chords, restore prior focus instead of `nav-cmd`, make audio rows tabbable (`A/main.rs:34–43,632`, `A/overlays.rs:349–367`). Verify `g`, Ctrl+K, Esc, Q; empty queue and keyboard-only device choice. Clear stale Person/Studio and dialogs on transitions (`A/main.rs:554–560`, `A/state.rs:897–903`); remove duplicate `divider` keys (`A/views/mod.rs:330,332`). |
| Mutations S | Refetch watched and task state after success (`A/views/detail.rs:77,110–115`, `A/client.rs:283–301,936–963`); toggle twice and assert opposite commands. Use one Play Next resolver for Enter/button (`A/state.rs:374,481–483`). Pass audio policy on load and apply or label restart-only settings (`A/views/settings.rs:137–144`, `A/state.rs:280`). |

## Tetrapod fixture register

Read-only metadata: `/health`, `/libraries`, `/libraries/{id}/items`, `/items/{id}`. 71 movies + 954 episodes across 36 shows + 28 YouTube videos = 1,053 playable items. IDs below are prefixes. Heuristic predictions use a port of the logic, not live AI decisions or decoded frames.

| Edge | Observation and Stage 3 oracle |
|---|---|
| Sidecars | 155 external-only + 255 mixed, external first in all mixed. Simulation predicts 134 incorrect heuristic selections (83 wrong embedded, 51 missing). Kill la Kill S1E1 `e69c279a` English SRT vs signs; Nichijou S1E1 `bdcf58d1` English ASS vs French; A Brighter Summer Day `7703346c` SRT vs none. Verify 10–11 with synthetic equivalents. |
| Audio | 5 Centimeters per Second `887a3633` and SPY x FAMILY CODE: White `ac1a4fd2` select Japanese. 23 series have varying layouts. `und` on Dune `2b4b92a9` can enable subs; Kung Fu Hustle `2822ef87` favours English dub. Prefer explicit original-language metadata; distinguish unknown and test `zh/chi/zho` (`C/decider.rs:236–253,328–336`). |
| Zero subs / artwork | Palm Springs `244cd4ec` and The Garden of Words `8d081a07` resolve off. Garden lacks backdrop; fallback 480 differs from fetched 400/320 (`A/views/mod.rs:47–54`, `A/state.rs:542–543,801–802`). Inherited backdrop tags may target wrong ID (`C/jellyfin.rs:958–964`, `C/models.rs:199–206`). Preserve owner, fetch exact key, clear failed inflight entries (`A/client.rs:760–772`). Test cold miss then successful retry; actual 404 unproven. |
| Titles / resolution | Preserve `eps1.0_hellofriend.mov` and `Your Name.` while stripping real release suffixes (`A/theme.rs:473,516`); 29 Mr. Robot titles affected in simulation. Account for width on 1920×804 and 3840×1600 (`C/models.rs:168–177`). |
| Dolby Vision | Arrival `7e5de360`, Kung Fu Panda 2 `ddf79a14`, Marty Supreme `f0c98ece` have HDR10/HDR10+ fallback. Verify DV badge, actual output and fallback separately on supported hardware. No DV-only fixture or colour proof. |
| Specials / missing numbers | No live season 0. Synthetic S0E1 + S1E1: keep Specials tab, prefer normal episode for Next Up. Add stable tie-break for 67 unnumbered Frieren, Evangelion and Lain episodes (`D/db.rs:418,621`, `A/views/detail.rs:217`). |
| YouTube | All 28 IDs recognized (`C/ecosystem.rs:21`); distinguish 1 channel from 28 videos and show date instead of `S2025E40100` (`D/db.rs:184`, `A/state.rs:860–865`). Check 16:9 cards. |

## Stage 3 verification plan

1. **Isolate first.** Use a temporary DB/cache/runtime/socket and stub Jellyfin + daemon with recorded calls, delayed replies, deterministic artwork, local test clip and sidecars. Deny outbound calls and live port 7878. No real credentials. GET alone is insufficient: decisions, artwork, segments and playback have effects. Settings can POST full config; palette `admin` + Enter can trigger a scan. Use `palette-row-nav:admin` instead. Keep exporter fake.
2. **Run failure tests first.** Gate each ledger row on red-before/green-after. Range suite: full 200, `0-`, bounded, suffix `-1`, clamped end, `-0`, past EOF, empty, reversed and multi-range. Assert status, headers and exact bytes for offline, cold and warm copies. Allow documented ignore for malformed/unsupported ranges. Inject ignored Range (200), wrong 206 offset, changed validator, upstream 404/502, stall, disconnect and truncation. Confirm reader/task release and no invalid cache publication. Local reader disconnect path looked sound (`D/proxy.rs:498–503`); upstream cancellation unproven.
3. **Run real input and visual assertions.** Rune `080b627`, `crates/rune-devtools/src/tooling/{script.rs,events.rs:406,headless/run_pool.rs:126,headless/timeline.rs:184–196}`. Run each flow in dark/light × 800×600/1920×1080. `--theme` alone sets system appearance; prepare separate `$LAB/{dark,light}/runefin/config.json` with matching `dark_mode`, `daemon_addr` set to the isolated stub, no environment override, and stub config matching it (`A/state.rs:191`, `A/main.rs:544`). Verify the actual root fill and requested address before mutations.

Save as `$LAB/smoke.json`:

```json
{"events":[
  {"t":0.2,"focus_key":"nav-home","ring":false,"wait_s":15},
  {"t":0.3,"type":"mark","name":"ready"},
  {"t":0.6,"type":"tap","key":"nav-settings"},
  {"t":1.6,"type":"mark","name":"settings"},
  {"t":1.8,"type":"scroll","x":600,"y":450,"dy":-500,"dur":0.3},
  {"t":2.5,"type":"key","name":"k","cmd":true},
  {"t":2.9,"type":"type","text":"admin"},
  {"t":3.6,"type":"mark","name":"end"}
]}
```

From repo root with a fresh release build, isolated stub running and `LAB` an absolute directory:

```sh
set -eu
: "${LAB:?set isolated test directory}"
for theme in dark light; do
  test -s "$LAB/$theme/runefin/config.json"
  for size in 800x600 1920x1080; do
    out="$LAB/out/$theme-$size"
    mkdir -p "$out"
    XDG_CONFIG_HOME="$LAB/$theme" target/release/runefin-app \
      --theme "$theme" --size "$size" --scale 1 --settle --realtime \
      --script "$LAB/smoke.json" --out "$out" --every 12 \
      --tree "$out/tree.json" --tree-at mark:ready,mark:settings
  done
done
```

`tree.0.json` and `tree.1.json` follow mark order; `tree.json` is final. For exact PNGs rerun per mark in separate directories replacing `--every 12` with `--start mark:settings --frames 1` (substitute mark name). Inspect `frame_0000.png`, tree `key`, `rect`, `focused`, `text`, `fill`, accessibility and warnings. Assert bounds and contrast independently: clipping produced no warning. Wait for real data and settled artwork, not just a tab. Missing/offscreen targets or invalid keys can exit 2. Scroll into view first; key names are case-sensitive, Space is `" "`.

| Flow in all four cells | Required result |
|---|---|
| Home scroll down/up, `j`/`l`, Tab, Q | `hero-band` moves and returns; focused visible card alone queued. |
| `nav-lib-<id>`, `l`, Down, `v` | Move one then a row (baseline 2 narrow, 7 wide with peek); `peek-*` only at ≥1040. |
| Scroll, `/`, type, Enter, Escape; double-click `lib-card-<id>` | `lib-filter-input` focus and reset verified; first match visible. `detail-scroll` opens and Back restores previous context. |
| Settings, Ctrl+K, `?`, `shortcuts-close`, `g` then `a`, `tab-users` | Scrollable settings, bounded palette, correct focus return, loaded fake users and zero unintended writes. |
| Local playback, `u`, `o`, `c`, Escape, drag `scrub-track`, PiP | Exactly one action per gesture, seek and track state match, HUD fades after 2.5 s wall time, Back unwinds. Repeat failure cases 04 and 15. |

Stage 1 ran settings/palette in four cells and longer navigation in dark narrow/light wide only. Stage 3 must rerun all cells and add playback. Finish with `./check` (format, strict Clippy, workspace tests), hardware stress and an artifact bundle per failing case: revision, fixture, script, redacted request sequence, marked trees and PNGs. Keep GPU, actual HDR, real Wayland/IME, disk-full and power-loss results explicitly unproven until exercised.
