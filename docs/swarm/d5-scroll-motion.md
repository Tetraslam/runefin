# Division 5: keyboard scrolling and motion at 120 Hz

Stage 1 design for Runefin `0c7f033`, Rune `080b627`. Paths below are relative to `crates/runefin-app/src` unless qualified. This is a blueprint, not a shipped fix.

## Contract and ownership

Returning to column zero must restore the original **28 pt** gutter, even during a reversal. Selection changes immediately. Only the viewport springs; no second animation on every poster. At rest there is no animation clock. Reduced motion lands at the same coordinates without travel.

One input updates one logical selection. `App` owns selection, intent generation and pending destinations; Rune owns layout, offsets, velocity, clipping and frame scheduling. The largest Home operation moves two independent viewports in one transaction: the page and one mixed-width shelf. A wheel or drag supersedes a keyboard target. Validate with actual keyed rectangles and offsets, then measure presentation separately. No Rune fork or app-side spring integrator.

## 1. Why the first poster sticks

`views/home.rs:215–247` puts `.px(28.)` on the **inner** row. The first card is at content x=28. `state.rs:570–604,720–722` asks `scroll_into_view_in` to make the card visible. Rune's `rune-runtime/src/runtime/scroll/edge.rs:26–33` uses `start - margin` when revealing to the left. Margin defaults to zero. From the right, it stops at offset 28, so the screen inset is `28 - 28 = 0`. Another Left sees a fully visible card. The opposite end can lose its trailing gutter too.

`rune-el/src/runtime/scroll/reveal.rs:17–18` constructs an unanimated reveal; `rune-runtime/src/runtime/scroll/x/overflow.rs:330–337` writes the offset and rests. Changing the card spring cannot smooth that jump. `.scroll_margin(28.)` repairs incidental reveals but doesn't animate them. Post's inbox also uses instant row reveal (`~/Programming/post/app/src/state.rs:1191`); borrow its accumulated destination for known-offset movement (`main.rs:65–66`, `state.rs:1201–1214`), not its 260 pt reset threshold. One wide step is 280 pt.

### Exact horizontal target

Keep padding inside the content **once**. Share the width decision with `views/mod.rs:189–190`. For `i = home_col`, `w[k] = 264` for a wide shelf or YouTube item, otherwise `164`. Gap 16. For `n > 0`:

```text
L = 28 + sum(w[k] + 16 for k < i)
W = 56 + sum(w) + 16*(n-1)
M = max(0, W - V)                       V = inner viewport width
```

Use measured `L`, `w`, `V`, `M` from the committed tree (below); these formulas double as the test oracle. Never allocate a widths vector per frame. If computing from fresh model data, fold once over the borrowed slice. A uniform step fails for mixed recently-added items.

```rust
fn shelf_x(i: usize, left: f32, w: f32, v: f32, max: f32, aim: f32) -> f32 {
    if i == 0 || max <= 0.0 { return 0.0; }
    if v < w + 56.0 {
        return (left + (w - v) * 0.5).clamp(0.0, max);
    }
    let lo = left + w + 28.0 - v; // minimum offset clearing right gutter
    let hi = left - 28.0;         // maximum offset clearing left gutter
    aim.max(lo).min(hi).clamp(0.0, max)
}
```

Use the previous requested destination for `aim`, else the live offset. This minimizes movement while keeping 28 pt clear. Column zero **always** targets `0.0`, even when `V < w`, the card appears visible, or an old glide is in flight. Don't subtract 28 from the current offset. At V=1100 with 12 wide items, W=3400, M=2300. From rest columns 0–2 stay at 0, column 3 targets 60, column 11 targets 2300. Returning left to column 1 from far right targets 280, then 0. For `[164,264,164]`, V=500, L₂=488, M=180, target₂=180.

### Dispatch and measurement

1. Replace the single `(scope, target)` pending slot with independent optional X/Y intents. Each holds a route/layout generation, viewport key, target key and policy. Coalesce by axis, latest selection wins. A horizontal key must not discard a pending vertical move. `dy` picks the next nonempty shelf, clamps the column, and queues **both** axes for the destination. Hero queues only `home-scroll → 0` and drops pending X. Keep existing prewarm on changed IDs; repeated Left at zero still requests zero. Do not issue competing native reveals or let the same handled arrow scroll a focused viewport again.
2. Map shelves 1/2/3 to `continue-watching`, `next-up`, `recently-added`. X keys: `shelf-scroll-{name}`, `{name}-card-{id}`. Y keys: `home-scroll`, `shelf-{name}`. Keep one `Option<f32>` aim per viewport, not one for the entire page. Reset on route replacement, new data or viewport size change. On Home refresh (`state.rs:765–779`), preserve selected ID if possible, otherwise choose a valid shelf and clamp the index. Empty data cancels intent. For `ScrollSource::{Direct,Momentum,EdgeReturn}` clear that axis's aim and invalidate outstanding reads; `None` alone is not user input. Use `.on_scroll_offset_state` with `tx.live_only()` for bookkeeping only, or a non-invalidating `Cell` via `.on_scroll_offset`.
3. Drain once in `poll` after input. The pinned API is **`tx.read_scroll_offset`**, not `tx.scroll_pos`. Queue `tx.read_layout(viewport, ...)`, `tx.read_layout(target, ...)`, then `tx.read_scroll_offset(viewport, ...)` as siblings in that order. Rectangles are `[x,y,w,h]` in scrolled window points. Share the first two results through request-local `Rc<Cell<Option<[f32;4]>>>` or preallocated generation-tagged slots. In the last callback check generation, mounted keys, positive viewport and finite values. With `a=0` or `1`, `start = p.offset[a] + target[a] - viewport[a]`, `extent = target[a+2]`, `V=p.viewport[a]`, `M=p.max[a]`. Use **live** offset to reconstruct geometry, **aim** only for choosing the destination. Avoid a geometry read for known zero. Bookkeeping callbacks call `tx.live_only()`; the selection mutation itself must commit.
4. Reads see the **pre-commit** tree (`rune-el/src/el/tx/rects.rs:13–28`, `tx/pick.rs:702`). For Peek reflow, resize, changed lists or a newly mounted route, wait for the new layout via `on_layout_tx` on the grid/target or a single deferred read on the next frame. Recompute row from the new column count. Retry a missing target once after commit, then discard/log the stale intent; never retry in an idle loop or fall back to an instant reveal. Ignore stale callback generations. No per-frame layout observer that reissues the same scroll.
5. Dispatch once per axis, even if the new target equals the live position but supersedes an old aim. Rune retargets existing velocity (`runtime/scroll/offset.rs:150–166,378–383`). Use `rune::tok::motion::SNAPPY` (0.25 s, zero bounce), **not** `Spring::SNAPPY` (0.5 s, 0.15 bounce). Do not call `tx.instant()` on this path.

```rust
// Keyed one-axis viewports. offset and span are measured on that axis.
let (x, y) = if horizontal { (target, 0.0) } else { (0.0, target) };
if span > 0.0 && (target - offset).abs() <= 2.0 * span {
    tx.scroll_to_with(scroll_key, x, y, motion::SNAPPY);
} else {
    tx.scroll_to_glide(scroll_key, x, y,
        rune::ScrollGlide::new().spring(motion::SNAPPY).pre_jump(false));
}
```

`scroll_to_with` normally cuts long trips to within two viewports first (`rune-el/src/el/tx/scroll.rs:393–437`). For unknown distances, including a direct return to zero, use the continuous branch. Rune reduces glides to jumps under reduced motion. No manual 120 Hz timer.

## 2. Vertical positioning

Use `start` and `extent` above for `top,h`. For a top-aligned shelf use `(top - 30.).clamp(0., M)`; hero is explicitly zero. For lists project the previous aim (or current offset) into the legal visibility interval:

```rust
fn reveal_y(aim: f32, top: f32, h: f32, vh: f32, max: f32,
            lead: f32, trail: f32) -> f32 {
    let k = ((vh - h).max(0.0) / (lead + trail).max(1.0)).min(1.0);
    let lo = top + h + trail * k - vh;
    let hi = top - lead * k;
    let y = if h >= vh { top } else { aim.max(lo).min(hi) };
    y.clamp(0.0, max.max(0.0))
}
```

| View and file | Viewport → target | Policy and wiring |
|---|---|---|
| Home `views/home.rs:31–94` | `home-scroll` → `shelf-{name}` | Top 30. Measure the whole shelf including title. Optional hero facts and the intervening queue invalidate fixed strides. Keep bottom padding 48. |
| Library `views/library.rs:118–136,328–344` | `lib-scroll` → `lib-row-{selected / cols}` | 22/22. Use actual grid columns, minimum 1. Same-row moves need no vertical change. Remove instant Peek reveal from button; share reflow path with V. |
| Detail `views/detail.rs:282–285,363` | `detail-scroll` → `ep-wrap-{id}` | 87/87 (85+2), one neighbour where possible. Up above episode zero returns to page top. Reconcile selected ID on season change. |
| Queue `views/queue_downloads.rs:28–53,119` | add `queue-scroll` → `q-row-{id}` | 20/20. Pass key into `page()`, remove mark's `on_mount` reveal, enqueue on selection and removal. |
| Downloads `views/queue_downloads.rs:232` | add `downloads-scroll` → `dl-row-{item_id}` | 20/20. Same helper. Measure wrapped errors and optional subtitles. |
| Admin `views/admin.rs:93,203,620` | add `admin-scroll-{tab.id()}` → stable row key | 48/24. Add selected ID/index per tab and keyboard handling to `move_selection`; currently falls through. Use `sess-{id}`, `user-row-{id}`, `task-{id}`, `key-{idx}`, `pl-{id}` as applicable. Reconcile indices on reload. For inner logs key the viewport separately and glide by `±max(1,V−48)` clamped to `[0,M]`. |

Padding must exist in content to provide end room: set list top/bottom padding to at least 20 where needed, Library to 22. Clamp at true ends rather than adding fake blank rows. If virtualizing Library, offscreen rows won't have rects. For uniform rows reserve exact height `h = max(card image height + 42)` and use `top = pad_top + row*(h+22)`; for unequal heights maintain measured row prefix sums. Include gap only between rows. Retarget once after mounting if metrics changed.

## 3. Edge fades and paint bounds

`rune-el/src/el/scroll.rs:181,188,464` and `runtime/scroll/edge.rs:9,50,332`: the mask follows the enabled axis, with strength `clamp(hidden_pt/15,0,1)` independently at each end. No gradient overlays. Keep the mask inside the target gutter.

- Home and Similar: `.scroll_x().scroll_x_wheel(true).scroll_edge_fade(20.).scroll_margin(28.)`. Keep `.px(28.)` on the strip, not the viewport. In Detail move the outer inset to the label and inner strip. For shadows test `.pt(22.).pb(10.)` instead of `.py(10.)`, with `.mt(-12.)` on the viewport to preserve the card baseline. Both axes clip, and hover scale plus glow can reach ~21 pt above a poster. Check title overlap before adopting.
- Tonight's queue: `.py(6.)` on content, `.scroll_edge_fade(18.).scroll_margin(28.)` on the viewport. Existing `TabBar` uses 18. Short dialog lists: 16 fade, 18 room.
- Vertical page: `.scroll_fade(rune::ScrollFade::strength(16.).linear().with_end(rune::ScrollFade::strength(20.).linear()))`. Use `scroll_margin(20.)` as incidental reveal fallback, 44 on Home. Include Peek, collections, Settings and SyncPlay. Keep the Admin log frame and border outside the masked inner scroller. Avoid blur passes and custom stop curves. Inspect nested corners, first/last edges, focus rings and both themes at fractional scale.

## 4. Shared motion

Use `theme.rs:165`'s `p.reduced_motion`. `rune-motion/src/tokens.rs` has no `motion::GENTLE` at this pin. Use the explicit pairs below (`../rune-ui/crates/rune-ui/src/motion.rs:24–69,152–156,240–257`). Durations are seconds, bounce zero. Use `matched` for changing parents, a stable keyed node for motion in a single parent. Don't invent an `El::glide()` API.

| Surface | Implementation |
|---|---|
| Hero action pill | `views/home.rs:136–164` has four wrapping actions, not a carousel. Add `hero_action` independent of `home_col`; Left/Right on hero select Play/Details/Queue/Download, Enter invokes that same action. Put one inert, accessibility-hidden `hero-rail-pill` in the active button wrapper. Match actual button bounds across wraps with `.matched("hero-rail-pill").matched_in_place().matched_motion(rune::tok::motion::SNAPPY)`. For a persistent measured overlay instead use `.motion(rune_ui::motion::LEAD).lead(rune_ui::motion::LEAD, rune_ui::motion::TRAIL)` (0.11/0.28). Choose one implementation. |
| Sidebar | Existing shell collapse uses `rune_ui::SIDEBAR_SPRING` (0.30); `settings/nav.rs:180–184` deliberately cuts colour. Add only an inert 3 pt active indicator inside the selected built nav item in `main.rs::nav_items`, matched in place as `nav-active` with that spring. Preserve `Current::Page`, focus and hit area; do not animate the entire row. |
| Seasons | `rune-ui/src/tabs.rs:151` disables glide. Use a local accessible tablist retaining keyboard/pick semantics and a 2 pt selected underline `.matched("season-rule").matched_in_place().matched_motion(rune::Spring::new(0.10,0.))`. Key episode group by season, opacity 0.14 in/instant out. Dense row selection cuts. |
| Peek | Stable `peek-pane` shell including hairline, width `356. + p.hair`, clipped parent. `.transition(Transition::move_edge(Edge::Trailing).combined(Transition::opacity()).springs(rune_ui::motion::SETTLE))` (0.30/0.24). Both toggles set `tx.motion` to matching enter/exit. Only inner `peek-{id}` fades 0.14 in/instant out. Disable remount fades on reflowed grid cards. |
| HUD | `views/player.rs:114,221,432`: `.transition(Transition::offset(0.,dy).combined(Transition::opacity()).springs(rune_ui::motion::SNAP))`, dy = −8 top, +8 bottom (0.22/0.16). Call `tx.animated()` on the timed hide edge only. `BRIEF.md:36` says 2.5 s; current code uses 2.8 s. Use one 2.5 s constant for wake and expiry. |
| Popover | On the removed anchor at `views/player.rs:739`, key by popover kind and replace `.motion(SNAPPY)` with `.transition(rune_ui::motion::popover(p, Side::Top, Align::End))` (Snappy 0.14/0.10, 2.8 pt travel). Keep the anchor pinned. |

Matched marks use `Transition::none()` for unmatched mount/unmount; omit matching, lead/trail and travel when reduced, use `Spring::NONE` for geometry. Rune's reduced opacity fallback is 0.18 s (`rune-motion/src/props.rs:42–89`). Verify no offset, scale or travelling focus indicator under reduction. Don't animate unrelated poll updates.

## 5. Frame budget and idle

**Baseline, not a pass.** Division 5's profiling specialist measured a scratch instrumented build, GET-only proxy, paced headless 60 fps, 1360×860 at 2×, discarding 200 frames. Home idle forced rendering: 0.673 ms thread CPU p50, zero view/commit, 81 allocations. Forced Home rebuild: 2.320 ms total, 0.401 ms view, 1,488 allocations. Movies: 3.494/0.739 ms, 2,493 allocations. Idle poll alone: 21–40 µs, 74 allocations. Unloaded mpv: 681 voluntary switches in 5 s. These are not live 120 Hz results. Whole-frame **<0.300 ms CPU p50 remains unmet** even without committing; Rune encode/submit accounted for roughly 0.52 ms in that probe. Keep the whole-frame target separate from app CPU.

Implement in dependency order:

1. `runefin-player/src/lib.rs:399–415,694–740`: publish snapshot/device revisions after changed state is stored and locks released; wake the UI after publication. Update inactive state before `surface.clear()`. Compare devices by value. Register a safe mpv event wakeup in addition to render wakeups before blocking the inactive/paused thread; commands, load, property changes and shutdown must all wake it. Unregister before freeing callback state. Avoid the 8 ms empty timeout and 120 ms inactive property reads.
2. `state.rs:941–1012`: acquire revisions before cloning snapshots/devices. Preserve PiP/clip state. Separate video presentation from full UI commits. Preserve fine position and 500 ms/10 s reporting and auto-skip deadlines independently of whole-second label changes. Arm `tx.wake_after(remaining)` for HUD and 2.4 s banner; recheck guards on wake. Only then return `changed` instead of `changed || playback.active`. Test pause/stop with no subsequent video frame.
3. `main.rs:542+` rebuilds layers/nav; Library constructs every row, `commands.rs` regenerates palette data. Cache stable model strings, IDs and command data on revision changes; virtualize rows with the geometry fallback above. Memo keys include content/art revision, selection, theme, width and density. No selection-driven rebuilding on spring-only frames. A skipped `view()` is not proof of an allocation-free executed `view()`.

### Reproduction and hard gates

Add an opt-in `perf` feature with `rune/frame-profile` and `procwatch` from the same pin, install `procwatch::alloc::Counting::system()` as counting allocator and use a release-equivalent build. Add allocation deltas scoped separately to poll and view with a known-allocation positive control. Record fixture, GPU, scale, refresh, profile and pacing. Add a deterministic fixture/input replay to the perf build before running; `--out` alone does not press keys.

```sh
bin=target/release/runefin-app
dir=$(mktemp -d /tmp/opencode/d5.XXXXXX)
RUNEFIN_SCENE=home "$bin" --realtime --frames 120 --fps 120 \
  --scale 2 --size 1360x860 --out "$dir/frames"
RUNEFIN_SCENE=home RUNE_FRAME_LOG="$dir/home.jsonl" "$bin" \
  --realtime --frames 1440 --fps 120 --scale 2 --size 1360x860
```

- Use PNGs for gutter, intermediate frames and settled-pixel comparisons. Exclude readback from timings. Repeat bare timing run for `movies` with `RUNEFIN_LIB` set, Detail and paused Player. Drop first 240 frames, report `cpu_ms`, `view_cpu`, commits, allocations, p50/p95/p99 by scene and by motion vs rebuild. Time poll separately. Require p50 thread CPU <0.300 ms; report poll+view <0.300 ms separately. Never substitute elapsed `--out` stderr for CPU or count an uninstrumented zero. Check actual 120 Hz presentation against 8.333 ms intervals on a live display, report missed refreshes.
- Zero allocations in idle poll and spring-only app work; **also** force warmed view executions and report nonzero counts as failures against zero-allocation view. Idle poll p50 <5 µs. Hidden HUD should not commit per decoded frame (goal ≤2 commits/s absent interaction).
- Live static window, no playback or incoming updates: let cleanup finish for 15 s, then observe 30 s. Require zero new frame-log entries, zero process CPU tick delta and no client GPU submissions/engine-time increase. Check unloaded mpv thread separately (≤2 voluntary switches and zero ticks in 10 s). Attribute daemon/compositor activity separately. Headless forced frames cannot establish idle. Live idle, real playback and 120 Hz pacing remain unproven.

## 6. Regression suite before shipping

Extend `main.rs::key_tests` beyond `Tx::default()`. Use pinned `crates/rune/tests/integration/scroll_x.rs:47–85` as the harness pattern: a fixture with real shelf/card builders, actual key handler, `Runtime::frame(1./120.)`, `scroll_offset_f64`, `scroll_max_f64`, and keyed `elements()` rectangles. Fail if not settled after 600 steps.

1. Record `card0.x - viewport.x = 28` at rest. Right past the fold to the end, settle, then Left to zero. Assert intermediate offsets on nontrivial moves, last gutter 28, final offset 0 and final inset identical to baseline within 0.5 device pixel. Repeat ten times with arrows and h/l. Compare layout boxes, not hover-scaled artwork.
2. Reverse after 2–4 frames; hold repeat, switch shelves at a high column, return via a shorter shelf, interrupt with wheel, and return to zero from >2 viewport widths. Assert no first-frame pre-jump, no stale destination, selected item visible, unrelated shelves unchanged. Repeat with mixed widths, no overflow, narrow viewport, absent hero, refreshed shorter lists and reduced motion.
3. Test j/k past the fold in all six views, first/last row, wrapped errors, season swaps, queue deletion and Peek crossing a column threshold. Verify one active mark, no competing mount reveal, HUD exits then disappears, pause/stop and banner expiry without further input. The specialist tested a scratch Library-shaped measured reveal; the production routes, end-to-end gutter fix and budget gates still require Stage 2 execution.
