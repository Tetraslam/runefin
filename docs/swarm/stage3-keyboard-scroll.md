# Stage 3C: keyboard and scroll QA

**Bugs 1–3 passed in the tested Home layout. Overall sign-off fails.** Fix the persistent toast blocking player controls and Peek retaining focus during filtering. Restore the prior selection after leaving a Person detail or New user. Rapid vertical navigation returned to the correct position but did not consistently meet the frame budget.

Tested `./target/debug/runefin-app` headlessly against the running `runefind`. At the first wheel run, HEAD was `42eb026` and the binary SHA-256 was `87a7f4b557684767a3b00d0d597bf8e19cb9280ca8aaabc33bfa8afecd16706f`. Paths below are relative to [stage3-renders/interactions/](stage3-renders/interactions/). Rectangles are `[x, y, width, height]`. At scale 1, one point is one pixel.

Captures and scripts are local only. Admin images and trees include real account and device information, server details and partial key identifiers. Redact before sharing.

## Bugs 1 and 3: Hero focus and activation

**Pass on Kung Fu Hustle**, dark, 1360×860. `hero/hero.json` produced these captures, each with a sibling `.tree.json.gz`:

| Input | PNG | Observation |
|---|---|---|
| Home | `hero/1-home.png` | `hero-action` surrounds Play at `[256,378,90.5,48]`. |
| `l` | `hero/2-details-focused.png` | Ring `[347.5,378,78.45,48]` extends 4 px around Details `[351.5,382,70.45,40]`. Footer changes from “Enter play” to “Enter open”. |
| Enter | `hero/3-detail.png` | `detail-scroll` `[232,8,1120,811]`, `det-hero` `[232,8,1120,384]` and Resume appear. |
| Esc | `hero/4-back-home.png` | Home returns with Details still selected. |

The app draws its own cursor. Native `focused` stays false on both buttons. No `cinema-root`, `cinema-surface`, `pip-dock` or `nav-now-playing` in any tree; playback was inactive after the run. PNG sampling was within 0.1 s of the marked trees. Episode-to-series routing was not tested.

## Bug 2: horizontal gutter and spring

**Pass on Continue Watching**, 1360×860, dark, scale 1, keys spaced 200 ms apart. Under `shelf/`, `01-home-before-t3.90.png` and `03-j-settled-gutter28-t4.95.png` put the first card at x=260 inside the viewport `[232,1352)` horizontally. `j` moved the shelf up 498 px without changing x. After five `l` presses, `06-l5-settled-t6.90.png` puts card zero at x=−340 (600 px scroll). Card five ends at −340 + 5×280 + 264 = 1324, leaving 28 px on the right. Five `h` presses restored x=260, **28 px left**. The PNGs `03-j-settled-gutter28-t4.95.png` and `11-h5-settled-gutter28-t9.50.png` have identical SHA-256 hashes.

`shelf/trajectory.csv` samples every frame. From the last `h` at t=7.80 s:

| Elapsed ms | 0 | 50 | 100 | 150 | 200 | 250 | 300 | 350 | 400 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Card x minus viewport x | −241.1 | −114.9 | −31.6 | 5.7 | 20.1 | 25.3 | 27.1 | 27.7 | 28 |

No snap or overshoot. See `shelf/04-l-glide-t5.65.png`, `shelf/05-l-glide-final-t6.00.png`, `shelf/07-h-glide-t7.65.png`, `shelf/08-h-final-glide-t7.85.png`, `shelf/09-h-final-late-t7.95.png`, `shelf/10-h-final-tail-t8.00.png`. No post-start frame exceeded the CPU budget. This run used a GET-only proxy without prewarming, audio-device POSTs or live events.

## Library, Peek and Back

**Fail: filter and Peek both own focus.** At 1360×860, dark, Peek was already open. Under `library/flow1/`, `02-movies.png` shows 72 titles. `03-l.png`, `04-v-close.png`, `05-v-open.png` show movement and the two toggles. Four more `l` presses reach the second Peek button (`09-l-peekfocus2.png`).

* `10-slash.png`, `11-blade.png`, `12-enter.png`: `/` focuses the filter while `peek-action-focus` remains at `[1169,715,159,42]`. Typing `blade` reduces the grid to two titles. Enter retains the filter.
* Esc drops Peek focus only. `g h` still works with keys 50 ms apart (`13-esc-gh.png`, `14-home-250ms.png`, `15-home-settled.png`). Both pages are readable 100 ms into the fade, then Home clears. `16-gm-again.png` still shows `blade` and two titles.
* Control without Peek focus: `library/flow3/06-esc.png` restores 72. `library/flow3/10-esc-gh-1frame.png`, `library/flow3/11-home.png`, `library/flow3/12-gm-again.png` confirm Esc, `g`, `h` one frame apart work and Movies stays unfiltered. Check the `/` handler in `main.rs` and `step_back` ordering. Clear Peek focus when opening the filter; test Enter with Play selected before filtering. Unintended playback is a risk, not an observed result.

**Back-stack order passes; cursor restoration fails.** Under `library/flow2/`, Blade Runner (`04-detailA.png`) → tap Harrison Ford (`05-person.png`) → `l`, Enter (`06-person-l1.png`, `08-detailB.png`, Blade Runner 2049) → Esc to Person (`09-esc-person.png`) → Esc to Blade Runner (`10-esc-detailA.png`) → Esc to Movies (`11-esc-library.png`) preserves the original movie selection. The Person card `[260,114,257,427.5]` has a mostly obscured blue ring, then no focused card on return. Detail resets Queue to Play (x=530.7 → 464, y=266.5; compare `04b-detailA-l.png` with `10-esc-detailA.png`). The square hero at `[232,8,1120,384]` covers the rounded top border.

One early `l` during library loading was lost at 2 s; no retained capture and no repro with 3.5 s waits. Duplicate `divider` keys also appeared on Peek and Detail.

## Vertical motion: correct return, intermittent stalls

The Home viewport origin stayed at `(232,8)`. All three shelves moved with the hero. Trees `tree.0.json.gz` through `tree.4.json.gz` in each directory give the following `hero-band` y coordinates in order:

| Run | Before | Down | Lower position | Up | Returned |
|---|---:|---:|---:|---:|---:|
| `wheel/`, 1024×640, dy −400 then +500 | 8 | −292 | −392 | −17 | 8 |
| `vertical/`, 800×600, `jjj` then `kkk`, 100 ms between keys | 8 | −876.42 | −882 | −5.23 | 8 |

Wheel PNGs: `wheel/frame_0060.png`, `wheel/frame_0080.png`, `wheel/frame_0120.png`, `wheel/frame_0140.png`, `wheel/frame_0180.png`. The two intermediate PNGs at 1.33 and 2.33 s are near the 1.30 and 2.30 s tree samples. `wheel/run.log` reports zero of 182 post-start CPU frames over 16.67 ms.

Keyboard PNGs: `vertical/frame_0060.png`, `vertical/frame_0090.png`, `vertical/frame_0120.png`, `vertical/frame_0150.png`, `vertical/frame_0180.png`. Recently Added settled at y=189, with the entire 322 px shelf inside the viewport ending at y=559. Play's ring returned to `[256,278,90.5,48]`.

All four keyboard runs had identical sampled geometry. `vertical/run.log`, `vertical/repeat1.log`, `vertical/repeat2.log` and `vertical/repeat3.log` reported 1, 0, 2 and 3 post-start CPU frames over budget respectively. Two runs peaked at **973.193 and 895.626 ms**. These aggregate timings include loading on a shared machine. They don't identify the slow input or prove a spring defect. A clean 60 fps experience remains unproven.

Two further alternating idle and key runs with 100 ms time markers had zero post-start overruns (`vertical/idle1.log`, `idle2.log`, `keys1.log`, `keys2.log`). The key runs had CPU p99 of 5.716 and 6.373 ms. The outliers were intermittent.

Replay from the repository root with `test=vertical`, `size=800x600`, `every=30` (wheel: `test=wheel`, `size=1024x640`, `every=20`):

```sh
d=docs/swarm/stage3-renders/interactions/$test
mkdir -p "$d/replay"
./target/debug/runefin-app --size "$size" --scale 1 --realtime \
  --script "$d/script.json" --out "$d/replay" --frames 183 --every "$every" \
  --tree "$d/replay/tree.json" --tree-at mark:before,mark:down,mark:bottom,mark:up,mark:after
```

## Admin, modal and Settings

**Navigation passes; focus return is incomplete.** Dark, 1360×860, scale 1. Paths in this table are under `admin/`, each with a matching `.tree.json`. The script used a temporary GET-only proxy to the live daemon. It blocked a startup audio-device POST and both theme writes. Config hash was unchanged. Theme persistence is untested. Do not replay `admin/script.json` against a writable server if config changes are unwanted.

| Input | PNGs | Observation |
|---|---|---|
| `g a`, `]` ×4 | `01-daily-ops.png`, `02-users.png`, `03-tasks.png`, `04-keys-plugins.png`, `05-logs.png` | Underline x=263, 335.6, 397.7, 535.5, 663.9. |
| `?`, Esc | `06-shortcuts.png`, `07-shortcuts-esc.png` | Sheet `[325,41.8,710,776.5]` closes to pixel-identical Logs. Sheet PNG precedes tree by 0.5 s. |
| `[` ×3, tap New user, Esc | `08-users-return.png`, `09-new-user.png`, `10-new-user-esc.png` | Modal `[450,299.8,460,260.5]` focuses username. Esc stays on Users but no node regains focus. Keyboard-only opener untested. |
| `g ,`, `j` ×14, `k` ×8 | `11-settings-top.png`, `12-settings-j14.png`, `13-settings-k8.png` | Content y=85 → −523 → −342. MAL Apply visible, then focus on Keep buffering while paused. |
| `t`, `t` | `14-theme-light.png`, `15-theme-restored.png` | Panel `#141416` → `#f4f1ea` → `#141416`. Pixel-identical return, focus and scroll preserved. |

Additional findings: Daily Ops calls the transcode cause unclear at y=221 while the session at y=415 names unsupported subtitles. Section headings differ by 16 px in x and use mixed case. Logs puts 47 chips before the text at y=1517 (fold y=819). Shortcuts content extends to y=938.8 past its y=740.8 viewport; scrolling it was not tested. Duplicate sibling keys observed: `status-pill` on the admin user row and `divider` on Home.

## Player: click isolation passes after manually dismissing a blocking toast

**Fail on entry.** The “direct play” toast intercepted clicks on Speed, Audio Output and Tracks. See `player/findings/toast-covers-hud-buttons-1360x860.png` and `player/findings/toast-covers-hud-buttons-800x600.png`. At 1360×860, the toast spans x=984–1340, y=778–840. Speed through Next span x=1003–1332, y=809–841. The toast covers all four centers and the end of the timeline. `player/findings/toast-still-open-at-11.5s.tree.json` confirms it outlasts the 4 s default. Check the missing `ToastHost::tick` in `main.rs` polling and position the toast clear of the controls even before timeout.

**172/172 steps passed after dismissing the toast.** The unmodified app used isolated config, a stub daemon and real mpv software playback with null audio. At each of 1360×860 and 800×600: Tracks 25, Audio Output 19, Speed 22, Chapters 20. See `player/contact-1360x860.png`, `player/contact-800x600.png` and `player/results.json`. Representative PNGs under `player/runs/tracks-1360x860/frames/`:

| Input | Evidence | Result |
|---|---|---|
| Header (992,410), padding (937,561), sampled controls | `0225-inside-header.png`, `0270-inside-padding.png`, `0315-inside-pop-aud-2.png` | Open, playing. Disabled secondary subtitle control also isolated. |
| Video, Pause, timeline, own toggle, Stop | `0720-outside-video.png`, `0810-outside-play-button.png`, `0900-outside-timeline.png`, `0990-outside-own-button.png`, `1080-outside-stop-button.png` | Dismissed without activating underlying target. |
| Video with no panel, reopen and click outside, video again | `1125-control-video-pauses.png`, `1215-outside-video-while-paused.png`, `1260-control-video-resumes.png` | Paused, still paused, resumed. |

Each run reported one intentional paused interval. State sampling at roughly 500 ms cannot rule out shorter glitches. Only Auto was exercised for audio output. No hardware video, touch or device switch coverage. `player/unit-tests.log`: 104 passed; the existing outside-click test covers Speed only and does not assert playback state. Replaying `player/main.py` requires recreating its removed `lab/` binary copy and clip.
