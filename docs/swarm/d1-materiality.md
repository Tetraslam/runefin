# Division 1 · Screening Room and Cinema Paper

Stage 1 blueprint against Runefin `0c7f033`, Rune `080b6271e3f0d3e15b2d7c0a718265217a6a8084` and the local `../rune-ui` path dependency. Paths below start in `crates/runefin-app/src/`. All changes are proposals. First fix the blank Settings body and clipped controls. Then make a single selected print appear to lift toward the viewer while its caption, neighbours and scroll position stay still.

## Boundaries and order

1. **D1 owns primitives** in `theme.rs`, new `ambient.rs` and `shell.rs`. Preserve the signatures of `floating_sheet(p)` and `glass_popover(p)` until callers migrate. `main.rs` registers modules and supplies environment values. `RunefinTheme::ScreeningRoom` with `dark=false` is Cinema Paper. Leave `Direction` themes on their own kit, shell and palette.
2. **One selected artwork revision is the unit of colour.** D2 owns the candidate list, image requests and media card composition; D3 owns Peek and Detail selection. Pass the winning image key to D1, never recreate its fallback logic. `App` owns visible selection, pending work and cached results. The daemon owns catalog metadata. A tint failure cannot block first paint, start playback, change selection or rewrite a title.
3. **One body measurement drives layout and navigation.** Keep `window`, `body`, `nav-cmd` and existing scroll-target keys. D7 owns dispatch; derive visible shortcuts from that same action set. Player bypasses the browse shell entirely. Coordinate the 25 fixes below with route owners, not a second set of views.
4. **Acceptance shape:** 760×520 minimum to 2560×1600, rail open/closed/resizing, 1×/1.5×/2×, dense 954-episode corpus, repeated media IDs, old artwork arriving after fast selection, white and black frames, both palettes, reduced motion and transparency.

## 1. Stock, ink and elevation

Use `screening_room_spec` as the only palette owner. Replace the two `ThemeDraft::surfaces` and `inks` tuples with the brief values below. Keep `TypeVoice`, `Selection::Bar` for kit lists, `MotionProfile::Snappy` and `ShellStyle::FloatingPanel`. Use `SurfaceStyle::TechnicalHairline` for browse controls; reserve custom lighting for the raised surfaces. `StudioLit` exists; `StudioLight` and `MotionProfile::Crisp` are not the local spellings. Set `Radii { xs:2., sm:4., md:6., lg:8., xl:10. }`. Apply `.ground(Texture::Grain, 0.025)` once, to the window stock only. When replacing AppShell, preserve its ground painting, not just the draft setting.

| Token in order | Screening Room | Cinema Paper |
|---|---|---|
| window / sidebar / panel | `0b0b0c / 101012 / 141416` | `ece8df / e6e1d7 / f4f1ea` |
| card / control | `1a1a1d / 222226` | `faf8f3 / ffffff` |
| ink / secondary / active fill | `eeeae2 / 9e9a91 / e5a95e` | `171614 / 615c54 / b05a1e` |
| shadow colour | black | `2a2118` |
| sheet rim top → bottom | white .13 → .055 | shadow .07 → .15 |
| inset top / bottom | white .045 / black .22 | white .90 / shadow .035 |
| sheet contact, middle, far | `1/2/0/.42`, `8/20/-4/.36`, `20/48/-12/.52` | `1/2/0/.07`, `6/16/-4/.08`, `18/40/-12/.14` |
| plate rest, lift | `1/3/0/.50`, `8/20/-5/.48`; `18/36/-8/.62` | `1/3/0/.16`, `7/18/-5/.20`; `16/32/-8/.28` |

Shadow tuples are `y / CSS blur / spread / alpha` in points, `x=0`. Use `p.hair` for one physical pixel. Keep generated `p.muted()` and `p.accent()` only when they pass contrast; use the secondary above as an explicit fallback. `p.accent()` returns `accent_ink`, `p.accent_fill()` the paint swatch. The latter on paper is **4.30:1**; dark faint `696660` on panel is **3.22:1**. Neither is small copy. Use `p.accent_on()` on solid active fills after testing. Amber marks play, progress and selection. Health uses semantic status ink. Replace ornamental amber with neutral ink.

```rust
use rune::{Color, El, Shadow, el};

fn drop_layer(c: Color, (y, blur, spread, a): (f32,f32,f32,f32)) -> Shadow {
    Shadow { x: 0., y, blur, spread, color: c.alpha(a), inset: false }
}
fn inset(y: f32, blur: f32, color: Color) -> Shadow {
    Shadow { y, blur, color, inset: true, ..Shadow::default() }
}
fn cover() -> El {
    el().absolute(0., 0.).w_full().h_full().a11y_hidden()
}
fn bevel(r: f32, hair: f32) -> El {
    cover().radius(r)
        .border_gradient(hair, Color::WHITE.alpha(0.26), Color::WHITE.alpha(0.07))
        .box_shadow(inset(hair, 1., Color::WHITE.alpha(0.14)))
        .box_shadow(inset(-2., 3., Color::BLACK.alpha(0.30)))
}
```

- **Sheet:** Post's `theme.rs` and `views_inbox.rs` separate the raised sheet from the ground. Use `col().radius(10.).fill(p.spec.bg_panel)` with three `.box_shadow(drop_layer(...))` calls. Put the content and transparent footer inside a separate `.clip_rounded(10.)` child. Paint a final `cover().radius(10.).border_gradient(p.hair, top, bottom)` with `inset(p.hair,0.,light)` and `inset(-p.hair,0.,shade)`. Never clip the shadow owner: a paired GPU specimen lost its shadow. Do not port Post's CPU field renderer. Today `floating_sheet` alone changes Admin and SyncPlay, not `AppShell`. Avoid nested raised sheets on these routes.
- **Plate:** in `views/mod.rs::{plate,still,card_at_width}` and Detail use a fixed 2:3 or 16:9 slot. The interactive parent gets `.hover_group().hover_motion(motion::SNAP, motion::SNAP_EXIT)` (250/200 ms). Inside, scale the plate only with `.group_scale(1.028)` per D2. Rest shadows stay outside the inner 8 pt clip; add the lift via `cover().radius(8.).box_shadow(...).shadow_outside().group_opacity(0.,1.)`. Clip art, then sheen, then `bevel(8.,p.hair)` above raster pixels. Sheen: `.linear_gradient(PI*0.78, [(0.,white.alpha(0.16)),(0.30,white.alpha(0.05)),(0.55,white.alpha(0.))]).group_opacity(0.,1.)`. Keep progress and offline marks clear. Draw selected 2 pt ring outside clip against a neutral separator. No transform on captions. Under reduced motion omit lift/scale, retain focus. `.motion(...)` alone does not time hover.
- **HUD:** `views/player.rs` removes the duplicate blur overrides and outer `.clip_rounded(12.)`. Dark in both themes. Use `.radius(10.).backdrop_blur(BackdropBlur::new(20.).saturate(1.25).brightness(0.82))` only on open popover chrome, never the video. Use `0e0e11` at .72 on decorative margins only; give text an opaque matching backing. When `cx.system_reduced_transparency()` is true, omit blur and use opaque fill. Use white .20→.07 rim and black drops `2/6/0/.42`, `18/44/-8/.62`. No grain on the film.

## 2. Ambient light without a second decode

In `client.rs::FetchArtwork` retain `images.load(arc)` and `img.warm()`. Clone the handle and key **before** sending `ArtworkLoaded` immediately. Limit probes to two blocking workers, deduplicate by `(owner, kind, width, image tag or request generation)`, prioritise visible art. Wait on the worker only. `with_mip` returns sRGB-encoded linear-premultiplied bytes in native gamut. Use `mip_to_rgba` for straight sRGB, including P3 and translucent inputs. Allocate at most one small mip. An optional fast path for known opaque sRGB JPEGs can borrow `with_mip` directly.

```rust
// ambient.rs
use rune::{Color, Image};
use std::f32::consts::TAU;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ambient { hue: f32, chroma: f32 }

impl Ambient {
    pub fn from_image(image: &Image) -> Option<Self> {
        let [w, h] = image.size()?;
        let mut level = 0;
        while (w.max(h) >> level) > 64 { level += 1; }
        let (_, _, px) = image.mip_to_rgba(level)?;
        Self::from_rgba(&px)
    }

    fn from_rgba(px: &[u8]) -> Option<Self> {
        const N: usize = 24;
        let lut: [f32; 256] = std::array::from_fn(|i| Color::srgb_u8(i as u8,0,0).r);
        let mut bins = [[0_f32; 3]; N];
        let (mut seen, mut hits) = (0_usize, 0_usize);
        for p in px.chunks_exact(4).filter(|p| p[3] >= 128) {
            seen += 1;
            let [r,g,b] = [p[0],p[1],p[2]].map(|v| lut[usize::from(v)]);
            let [l,a,b,_] = Color { r,g,b,a:1. }.to_oklab();
            let c = a.hypot(b);
            if !(0.12..=0.95).contains(&l) || c < 0.025 { continue; }
            let i = (b.atan2(a).rem_euclid(TAU) * N as f32 / TAU) as usize % N;
            let weight = c.min(0.16);
            bins[i][0] += weight;
            bins[i][1] += a * weight;
            bins[i][2] += b * weight;
            hits += 1;
        }
        if hits == 0 || hits * 50 < seen { return None; }
        let [w,x,y] = (0..N).map(|i| -> [f32;3] {
            std::array::from_fn(|k| bins[(i+N-1)%N][k]+bins[i][k]+bins[(i+1)%N][k])
        }).max_by(|a,b| a[0].total_cmp(&b[0]))?;
        Some(Self { hue: y.atan2(x), chroma: x.hypot(y)/w })
    }

    pub fn tone(self, dark: bool) -> Color {
        let (l,cap) = if dark { (0.34,0.070) } else { (0.92,0.035) };
        let c = self.chroma.min(cap);
        Color::from_oklab_mapped([l,c*self.hue.cos(),c*self.hue.sin(),1.])
    }
}
```

`spawn_blocking(move || { probe.wait().ok()?; Ambient::from_image(&probe) })` produces an optional tint. Return `DaemonResp::AmbientLoaded { cache_key, generation, tint }` even for a neutral result. Separate HTTP/decode/join failure from successful grey: clear inflight on every exit, allow bounded retry, expire tints with their image. `state.rs::poll` discards stale generations; cache late valid results but never assign them directly to the current selection. Re-resolve the winning visible key after draining messages. Retain the prior tint only while a replacement is pending; fade to neutral on missing art or failure. Call `tx.animated()` on a visible change from poll unless reduced or directly manipulating. Never override a drag's `tx.instant()`.

```rust
use rune::{El, Spring, el, tok::motion};
use rune_ui::Paint;

pub fn glow(p: Paint, key: &'static str, t: Option<Ambient>,
            center: [f32;2], radii: [f32;2]) -> El {
    let (c,a) = t.map_or((p.spec.bg_panel,0.), |v|
        (v.tone(p.dark()), if p.dark() { 0.50 } else { 0.45 }));
    el().key(key).absolute(0.,0.).w_full().h_full().a11y_hidden()
        .motion(if p.reduced_motion { Spring::NONE } else { motion::DRIFT })
        .radial_gradient(center, radii, [
            (0.,c.alpha(a)), (0.35,c.alpha(a*0.62)),
            (0.70,c.alpha(a*0.18)), (1.,c.alpha(0.)),
        ])
}
```

`rune-el/src/el/visuals/paint.rs:145–169`: centre normalized, radii in points, up to 16 stops, first eight colours spring in Oklab. Geometry does not spring. Linear and radial occupy the same slot; use separate siblings. Keep four stops mounted even at zero alpha.

| Surface | Stable parent / key | Centre and radii | Stack back to front |
|---|---|---|---|
| Home | `hero-band` / `hero-ambient` | `[.72,.35]`, `[620,380]` | panel, top-anchored art, spill, bottom and left fades, copy |
| Detail | stable `det-hero` / `detail-ambient` outside `det-bg-{id}` | `[.16,.62]`, `[340,300]` | art, spill, fades, lifted poster, copy |
| Peek | `peek-pane` / `peek-ambient` outside `peek-{id}` | `[.50,.28]`, `[340,420]` | panel, spill, masked art, opaque register |

On Peek drop the card fill and opaque bottom vignette. Apply `.mask_linear(PI, [(0.,0.94),(0.28,0.86),(0.52,0.58),(0.74,0.24),(0.90,0.05),(1.,0.)])` to the image. On Hero and Detail make the left fade **opaque through the full copy bounds**, including wrapped controls. For band width `w`, let `u=(copy_right+16.)/w`. When `u<0.8`, use `FRAC_PI_2` stops `(0,1),(u,1),(u+(1-u)*.42,.30),(1,0)` with panel colour; otherwise put copy below the art on solid panel. Keep `hero_vignette_vertical` ending opaque. No glow above the copy backing. This isolates text even during spring overshoot. Switch ink and backing together without interpolating opposite themes. Test 4.5:1 for all normal copy and 3:1 for focus boundaries, including selected and hover states. Do not rely on a hue cap alone.

**Evidence:** a scratch probe of 201 cached images, best of 15 per image at opt-level 1 using borrowed mips, measured 81/104/125 µs median/p95/max. Four neutral results. This excludes JPEG decoding and does not certify the normalized path. Benchmark the final path in release without best-of filtering, target extraction p95 <1 ms, report decode separately. Sweep 360 hues × 11 chromas × 21 opacities in both themes. Test grey, transparent, P3, black, white, tiny red patch, wraparound reds, stale A→B→A and failed replacement. On GPU a mid-transition frame must differ from both endpoints; reduced motion must land immediately.

## 3. Type, time and catalog names

Keep `fonts::FONTS` and `fonts::FAMILIES`. Sizes below are size/line height in points, then weight.

| Role | Helper |
|---|---|
| Home / Detail / Peek | `serif(44.,600.,48.)`, `serif(36.,600.,40.)`, `serif(26.,600.,30.)`. Source Serif 4 tracking `-0.015 * size` in points. |
| Shelf / navigation / episode | `serif(20.,600.,26.)`, `sans(13.,450.,16.)`, `sans(14.,500.,20.)`; Inter `"'calt' 1, 'ss03' 1"` |
| Register | sentence-case `sans(11.5,450.,15.)`; year and runtime `num(12.,500.,16.)` with `"'tnum' 1, 'calt' 1, 'ss03' 1"` |
| Catalog ID, timecode, codec / keycap | `mono(12.,500.,16.)` / `mono(10.5,500.,14.)`. CommitMono is fixed-width already; `tnum` is inert. Bundled weights 400/500. Replace 600 requests. |

`views/mod.rs::catalog_register`: remove tracked uppercase labels, replace expanding cells with content width and `.gap(28.).flex_wrap()`. Use real facts such as `jpn 5.1 · eng ass`, omit unknowns. If retaining player uppercase microtype, tracking is `0.11 * size`, not `0.11` points.

```rust
pub fn finish(now: i64, remaining: f64, speed: f64) -> Option<(String, i64)> {
    if !remaining.is_finite() || remaining < 1.0 { return None; }
    let rate = if speed.is_finite() && speed > 0.0 { speed } else { 1.0 };
    let shifted = now.checked_add((1000.0 * remaining / rate).round() as i64)?
        .checked_add(30_000)?;
    let rounded = shifted.div_euclid(60_000).checked_mul(60_000)?;
    let t = rune::LocalTime::at(rounded);
    Some((format!("ends at {:02}:{:02}", t.hour, t.minute),
          now.checked_add(60_000 - shifted.rem_euclid(60_000))?))
}
```

Pass `cx.unix_ms()` from `main::view`. Use the actual playable episode, `remaining_secs()` for resume, `runtime_secs` for restart, effective library speed or 1. Player `build_bottom_hud` uses `duration - display_pos` and `pb.speed`. While visible and idle/paused, `cx.wake_at_unix(next)` at the returned boundary; playing updates come from playback. Omit for unknown duration/live. Test midnight, DST at destination, 29/30 s, 2×, NaN and zero speed.

**Replace `theme.rs::clean_display_title` in this order.** The read-only tetrapod sample covered 71 movies, 36 shows, 28 YouTube items and 954 episode rows. The old helper damaged 29 Mr. Robot titles and three punctuated titles.

1. Trim whitespace only. If every character is whitespace or invisible formatting, return `Untitled`. Preserve interior joiners, Unicode and deliberate punctuation. Return titles with spaces unchanged. Never strip terminal dots by default.
2. Recognise one separator only: ≥2 dots or ≥3 underscores, ≥3 nonempty tokens, not all single characters. Require a known technical token, an outer separator pair or an explicit episode code before rewriting. Otherwise preserve the string. Match technical tokens ASCII case-insensitively, exactly or before a `-` suffix. Keep the existing stop list, but only strip `dual/web/hdr/dv/repack/proper` immediately before a strong tag. Include `1080i`, `webdl`, `av1`, `blu-ray` and `hdtv` as strong tags.
3. Cut at the first strong tag after token zero. Strip the **last** plausible release year before that cut only when adjacent to the technical suffix after removing weak tags. Prefer a supplied production year when available. Never consume the only title token. Join remaining tokens with one space.
4. Add `clean_episode_title(raw: &str, series: Option<&str>, number: Option<i32>) -> String`. Match the full series prefix on a UTF-8 boundary plus a separator, then trim ` -–:` and remove a leading `E<digits>` or `S<digits>E<digits>` token. Preserve real series-leading prose. Only for a normalized release name parse a bare `01` or `01v2` as `Episode 1`. Use the server number for genuinely empty labels, not to overwrite a parsed filename. Keep YouTube outside this episode path. Apply in Home, Detail, player title construction in `state.rs` and both palette projections in `commands.rs`. No change to raw search data, IDs or playback order.

| Regression fixture | Expected display |
|---|---|
| `Your Name.`, `Yuri saved my life.`, `I Liked the Pixels...`, `eps1.0_hellofriend.mov`, `S.W.A.T.`, `House vs. God` | byte-identical |
| `Blade.Runner.2049.2017.1080p` | `Blade Runner 2049` |
| `.Neon.Genesis.Evangelion.Episode.01.` | `Neon Genesis Evangelion Episode 01` globally, `Episode 01` in series |
| `_Puella_Magi_Madoka_Magica_-_01v2_` with matching series and server number 1080 | `Episode 1` |
| `Serial Experiments Lain E01 Weird` in series | `Weird` |
| U+200E only | `Untitled` |

## 4. Shell and chrome

First remove the Settings exception in `main.rs::view`: `.fill_body(true).header_idiomatic()` and a growing `.min_h(0.)` content child. Then use local `shell.rs` for expanded Screening Room only. Current AppShell styles cannot raise rail and body independently. Retain `AppShell` for compact and direction themes, with `.compact_foot(...)` containing Commands and Settings. Keep native frame, `rune_kit::root(window, layer)` and `cx.keyboard_focus_only()`. Reserve only `el().key("drag-inset").absolute(0.,0.).w_full().h(8.).window_drag()` outside controls.

- Rail `.pl(8.).py(8.)`, then a single 8 pt handle gap. Inner panel radius 10, padding 10, sidebar base plus panel wash .68/.72, edge ink .09/.10. Default width 224; 202 below 1300, 180 below 1050. Respect manual width 180–380. Below 800 use compact, no hidden width subtraction. Preserve preference across resize. Disable hidden toggle in compact; expose a visible restore button in expanded body, Ctrl+B and Ctrl+backslash in help and palette.
- Nav `.key(key).role("button").label(label).w_full().h(30.).px(8.).gap(10.).radius(8.).center_y().focusable(true).keyboard_focus_only().on_press(go)`. Icon 16; row gap 1. Active 600 and ink .09/.07, no second bar. Hover .05/.04 inactive only. Separate keyboard focus outline. Group title 11.5/15 at 500, 16 above, 5 below, no repeated rule. Foot divider ink .07/.075 with 6 either side. Keep `nav-cmd` mounted or return focus to the visible restore button.
- Animate rail width `open ? w : 0` and inner absolute x `open ? 0 : -w` via `.motion(rune_ui::SIDEBAR_SPRING).clip_soft(0.)` on the wrapper and same spring on slide. Omit handle and remove closed controls from focus. Handle `.cursor(Cursor::ResizeColumn).hover_group().on_drag(|s: &mut App,d: &mut Drag,tx: &mut Tx| { tx.instant(); s.sidebar.drag(d); })`, child `.size(3.,44.).radius(1.5).fill(ink.alpha(0.14)).group_opacity(0.,1.)`. Use .12 light. No spring under reduced motion.
- Footer `.h(38.).px(18.).gap(12.).center_y().border_sides([p.hair,0.,0.,0.], rule)` with **no fill**. Remove duplicate divider. Hint gap 6, keycap 18, label `sans(12.,400.,16.)`. Reserve `all keys` first, drop low-priority whole pairs before overflow, clip only as last resort with `.grow(1.).shrink().min_w(0.).clip_soft(0.)`. Measure body, not window. At 800 pt the old last hint ended at x=859.

## 5. Ranked integration checklist

`R` = visible in a specialist's headless release render; `S` = source inspection. Proposed remedies still require integration tests. Player was not launched against live media.

| # | Finding | Replacement and check |
|---|---|---|
| 1 R | Blank Settings | Apply §4 fill fix. Verify actual fields and bottom footer, not just the heading. |
| 2 R | Detail CTA and Enter disagree | On matching `DaemonResp::Detail`, resolve `next_episode` into season and row by ID; set `scroll_to_pending` to `detail-scroll` / `ep-wrap-{id}`. Both actions use the same target, including specials. |
| 3 R | Narrow actions clipped | Home, Library, Detail use `.flex_wrap()` instead of text `.wrap()`. Move Detail actions below band per D3. |
| 4 S | Back resets selection or loops | Replace `prev_route` bounce with push/pop snapshots keyed by route, item ID and scroll anchor. Restore after layout via `tx.scroll_into_view_in`. |
| 5 R | Loading reads as empty | `None` draws reserved plates; empty success alone shows no matches. Reject mismatched Person/Studio responses by name and generation. |
| 6 S | Failures announce success | Check HTTP result and `is_error`; `Toast::danger(title)` on failure. Add retryable failed-load state. Refetch matching detail after successful `SetPlayed`. |
| 7 S | False live server dot | Unknown → connecting, verified sync → age, disconnected → offline with last known age. No invented direct-play state. |
| 8 R | Hero crops faces and covers corners | `.pixels_fit(..., SurfaceFit::Fill).surface_anchor(Align::Center,Align::Start)` for backdrops; inner clip per §1. Test House and Kung Fu Hustle. |
| 9 R | Ragged grid | Measure usable `grid_w` via `.on_layout`; poster columns `floor((grid_w+12)/188).max(1)`, width `(grid_w-12*(cols-1))/cols`. Same projection for keys. Never reserve Peek twice. |
| 10 R | Duplicate hero and inaccessible queue | D2 shared shelf projection; exclude hero ID from Continue, use `media_card` with queue occurrence keys. Add library previews only when real data exists. |
| 11 R | Amber everywhere | Neutral genres, person/studio labels and toggles; semantic health. Apply §1. |
| 12 R | Overspread facts | §3 content-width register; wrap before truncating studio. |
| 13 R | Credit pill cloud | One `text(role).w(88.)` plus wrapping plain linked names per role below episodes. Keep focus and hover visible. |
| 14 R | Repeated episode actions | `.hover_group()` and `.group_opacity(if selected {1.} else {0.},1.)` for decorative reveal. Gate hidden actions' hit/focus separately. Display codec exceptions only. |
| 15 R | Fictional footer keys | Settings/Admin/SyncPlay show only working navigation, palette and help. Apply §4 priority pruning. |
| 16 R | Idle devices dominate Ops | Show active streams first and one idle count. Age-stamp results, coalesce refresh every 5 s only while visible. |
| 17 S | One-click destructive actions | `ConfirmButton::new(key,label,state,access).confirm_label(...)` then `.on_confirm(...)`. Per-target `ConfirmState`; disarm if queue membership or download ID changes. |
| 18 S | HUD cuts abruptly | Stable `hud-top` and `hud-bottom` with `.transition(Transition::opacity())`; `tx.animated()` on idle removal unless reduced. No invisible hit regions. |
| 19 S | Arrow keys seek behind Tracks | Resolve open popover Up/Down/Enter/Esc before transport; scroll selected row into view. Share activation with pointer. |
| 20 S | Boxed player controls overflow | Local `rune::Icon` glyphs in 32 pt hit targets, named and labelled. Keep play, volume, tracks, next; overflow others via `icons::MORE`. |
| 21 S | Permanent engineering readouts | Remove unconditional direct-play toast and hardcoded badge. Show verified diagnostics on demand or buffering only. |
| 22 S | Browse keys leak into playback | Player-only dispatch; `F` → `tx.toggle_full_screen()`, `M` mute. End unmatched player handling before theme shortcuts. |
| 23 S | Slow play feedback | Set generation-scoped `pending_play` immediately; show black with title until first frame. Move optional prewarm off critical path. Restore prior route on failure/cancel. |
| 24 S | Scrub preview jumps | `.on_pointer_move_local(...)` plus `.on_hover_change(...)`; centre time box with `.ml(-w/2.)`. Keep preview until acknowledgement within 1 s of target, error, timeout or new item. |
| 25 S | PiP covers footer | `.size(328.,184.5).pin(None,None,Some(20.),Some(58.))`; reveal controls on hover or keyboard focus. Verify 20 pt clearance above 38 pt footer. |

## Proof before merge

Run `./check` (format, workspace Clippy with warnings denied, workspace tests). Add deterministic fixtures for all title cases and clock boundaries. Compare both themes at 760, 800, 1040 and 1360 pt with rail open/closed, keyboard-only and pointer parked elsewhere. Check focus return, settings fields, footer bounds, right grid edge, no shadow clipping, no poster-caption movement and no Peek seam. Profile cold and warm art separately, plus dense scroll with and without sheen. Validate HUD against local synthetic bright frames, not account playback. The 150 ms room-darkening target is input to visible feedback, not proof of decoded video.

**Verification scope:** pinned `rune-core/src/color.rs`, `rune-image/src/readback.rs`, `rune-el/src/el/{visuals/paint,visuals/interaction,motion,tx}.rs`, `rune-el/src/runtime/cx/clock.rs`, `rune-motion/src/tokens.rs`; local `rune-ui/src/{theme,settings/shell,confirm_button}.rs`. Scratch checks covered API calls, clock arithmetic, titles, shell and GPU material specimens. Integrated contrast, extraction timing after normalization, live video and drag behaviour remain unproven.
